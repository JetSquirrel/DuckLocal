//! S3 over plain HTTPS with hand-rolled SigV4 signing: listing buckets and
//! objects, reading the end of one, and uploading a new one.
//!
//! DuckDB's httpfs can read `s3://` files but cannot enumerate them, so the
//! sidebar talks to the S3 REST API directly (ListBuckets / ListObjectsV2).
//! Nor can it send a file as it is, which an encrypted one has to be
//! (`storage::encrypted_parquet`).
//! All functions here are blocking; UI code must call them via `smol::unblock`.

use std::io::Read;
use std::time::Duration;

use anyhow::{anyhow, Result};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::i18n::trf;

/// Entries returned per prefix level before the listing stops paginating.
const MAX_LIST_ENTRIES: usize = 1000;

/// In-memory S3 credentials. Lives only for the session, never written to disk.
#[derive(Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub key_id: String,
    pub secret: String,
}

/// By hand, so a debug print or a log line cannot carry the key.
impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct S3Object {
    pub key: String,
    pub size: i64,
}

/// One level of a bucket listing: "subdirectories" plus the files directly
/// under the requested prefix.
#[derive(Clone, Debug, Default)]
pub struct S3Listing {
    pub prefixes: Vec<String>,
    pub objects: Vec<S3Object>,
}

pub fn list_buckets(config: &S3Config) -> Result<Vec<String>> {
    let body = s3_get(config, None, &[])?;
    let parsed: ListAllMyBucketsResult = quick_xml::de::from_str(&body)?;
    let mut names: Vec<String> = parsed
        .buckets
        .map(|b| b.bucket.into_iter().map(|entry| entry.name).collect())
        .unwrap_or_default();
    names.sort();
    Ok(names)
}

pub fn list_objects(config: &S3Config, bucket: &str, prefix: &str) -> Result<S3Listing> {
    list_pages(prefix, |query| {
        let body = s3_get(config, Some(bucket), query)?;
        Ok(quick_xml::de::from_str(&body)?)
    })
}

fn list_pages(
    prefix: &str,
    mut fetch: impl FnMut(&[(String, String)]) -> Result<ListBucketResult>,
) -> Result<S3Listing> {
    let mut listing = S3Listing::default();
    let mut token: Option<String> = None;
    let mut seen_tokens = std::collections::HashSet::new();
    loop {
        let mut query = vec![
            ("list-type".to_string(), "2".to_string()),
            ("delimiter".to_string(), "/".to_string()),
            ("prefix".to_string(), prefix.to_string()),
            (
                "max-keys".to_string(),
                (MAX_LIST_ENTRIES - listing.objects.len() - listing.prefixes.len()).to_string(),
            ),
        ];
        if let Some(token) = &token {
            query.push(("continuation-token".to_string(), token.clone()));
        }
        let page = fetch(&query)?;
        let remaining = MAX_LIST_ENTRIES - listing.prefixes.len() - listing.objects.len();
        let prefixes = page.common_prefixes.into_iter().map(|p| p.prefix);
        let objects = page.contents.into_iter().filter(|c| c.key != prefix);
        let added = prefixes.len().min(remaining);
        listing.prefixes.extend(prefixes.take(added));
        listing
            .objects
            .extend(objects.take(remaining - added).map(|object| S3Object {
                key: object.key,
                size: object.size,
            }));
        if !page.is_truncated {
            break;
        }
        let hit_cap = listing.prefixes.len() + listing.objects.len() >= MAX_LIST_ENTRIES;
        token = page.next_continuation_token;
        if hit_cap
            || seen_tokens.len() >= MAX_LIST_ENTRIES
            || !token
                .as_ref()
                .is_some_and(|t| !t.is_empty() && seen_tokens.insert(t.clone()))
        {
            break;
        }
    }
    listing.prefixes.sort();
    Ok(listing)
}

struct Endpoint {
    scheme: &'static str,
    host: String,
    /// AWS S3 requires virtual-hosted style; S3-compatible services
    /// (MinIO, R2, OSS) commonly serve path style.
    virtual_hosted: bool,
    prefix: String,
}

fn parse_endpoint(raw: &str) -> Result<Endpoint> {
    let url = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let uri: ureq::http::Uri = url.parse()?;
    let scheme = match uri.scheme_str() {
        Some("https") => "https",
        Some("http") => "http",
        _ => anyhow::bail!("Unsupported S3 endpoint scheme"),
    };
    let authority = uri
        .authority()
        .ok_or_else(|| anyhow!("Missing S3 endpoint host"))?;
    anyhow::ensure!(
        !authority.as_str().contains('@') && uri.query().is_none(),
        "Unexpected credentials or query in S3 endpoint"
    );
    let mut host = authority.host().to_ascii_lowercase();
    anyhow::ensure!(!host.is_empty(), "Missing S3 endpoint host");
    let virtual_hosted = host.ends_with(".amazonaws.com") || host.ends_with(".amazonaws.com.cn");
    if let Some(port) = authority.port_u16() {
        if port != if scheme == "https" { 443 } else { 80 } {
            host.push_str(&format!(":{port}"));
        }
    }
    Ok(Endpoint {
        scheme,
        host,
        virtual_hosted,
        prefix: uri.path().trim_end_matches('/').to_owned(),
    })
}

/// Whether a bucket cannot be a subdomain of `endpoint`: a server on this
/// machine, or one reached by its IP address. DuckDB puts it there unless
/// told otherwise.
pub fn needs_path_style(endpoint: &str) -> bool {
    let Ok(endpoint) = parse_endpoint(endpoint) else {
        return false;
    };
    let host = endpoint.host.as_str();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name == "localhost"
        || name
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok()
}

/// A request the server answered with an error.
#[derive(Debug)]
struct Refused {
    status: u16,
    message: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refused {}

/// The status of an answer that was an error; `None` when none came.
fn refused_with(error: &anyhow::Error) -> Option<u16> {
    error
        .downcast_ref::<Refused>()
        .map(|refused| refused.status)
}

/// `s3://bucket/key`, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Address {
    pub bucket: String,
    pub key: String,
}

impl S3Address {
    pub fn parse(uri: &str) -> Option<Self> {
        let (bucket, key) = uri.strip_prefix("s3://")?.split_once('/')?;
        (!bucket.is_empty() && !key.is_empty() && !key.ends_with('/')).then(|| Self {
            bucket: bucket.to_string(),
            key: key.to_string(),
        })
    }
}

/// The most S3 takes in one PUT.
const MAX_PUT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Whether there is an object at `at`. A key that may not read answers `false`
/// for one it is not told about; [`put_new_file`] has the server check again.
pub fn object_exists(config: &S3Config, at: &S3Address) -> Result<bool> {
    exists_in(config, &mut config.region.clone(), at)
}

fn exists_in(config: &S3Config, region: &mut String, at: &S3Address) -> Result<bool> {
    let first_byte = Request {
        range: Some("bytes=0-0".to_string()),
        max_bytes: 1,
        ..Request::object(at)
    };
    match send(config, region, &first_byte) {
        Ok(_) => Ok(true),
        Err(error) => match refused_with(&error) {
            // No such range: the object is there, and empty.
            Some(416) => Ok(true),
            // 403 is also what a missing object reads as without the right
            // to list the bucket.
            Some(403 | 404) => Ok(false),
            _ => Err(error),
        },
    }
}

/// Up to `max` bytes of an object, starting `from_end` before its end.
pub fn read_end(config: &S3Config, at: &S3Address, from_end: u64, max: usize) -> Result<Vec<u8>> {
    let end = Request {
        range: Some(format!("bytes=-{from_end}")),
        max_bytes: max as u64,
        ..Request::object(at)
    };
    send(config, &mut config.region.clone(), &end)
}

/// Upload the file at `path` as a new object. Refused when there is one
/// already: nothing here replaces what someone else keeps in the bucket.
pub fn put_new_file(config: &S3Config, at: &S3Address, path: &std::path::Path) -> Result<()> {
    let taken = || {
        anyhow!(trf(
            "error.s3.object_exists",
            &[&format!("s3://{}/{}", at.bucket, at.key)]
        ))
    };
    let size = std::fs::metadata(path)?.len();
    if size > MAX_PUT_BYTES {
        return Err(anyhow!(trf(
            "error.s3.too_large",
            &[&format!("{:.1}", size as f64 / (1u64 << 30) as f64)]
        )));
    }
    // Asked here as well, for the bucket's region: a PUT sent to the wrong
    // one is cut off while its body is still going out.
    let mut region = config.region.clone();
    if exists_in(config, &mut region, at)? {
        return Err(taken());
    }
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    let put = Request {
        upload: Some(Upload {
            path,
            sha256: hex(&hasher.finalize()),
        }),
        ..Request::object(at)
    };
    send(config, &mut region, &put)
        .map(drop)
        .map_err(|error| match refused_with(&error) {
            Some(412) => taken(),
            _ => error,
        })
}

/// Signed GET against the bucket (`None` = service-level ListBuckets) and
/// return the response body.
fn s3_get(config: &S3Config, bucket: Option<&str>, query: &[(String, String)]) -> Result<String> {
    let request = Request {
        bucket,
        query,
        ..Request::default()
    };
    let body = send(config, &mut config.region.clone(), &request)?;
    Ok(String::from_utf8(body)?)
}

/// The longest listing or error body read.
const MAX_BODY_BYTES: u64 = 10 * 1024 * 1024;

struct Request<'a> {
    bucket: Option<&'a str>,
    /// The object, or `None` for the bucket itself.
    key: Option<&'a str>,
    query: &'a [(String, String)],
    range: Option<String>,
    /// A GET without one, and a PUT of a new object with.
    upload: Option<Upload<'a>>,
    /// The answer is read this far; what is left of it is dropped.
    max_bytes: u64,
}

struct Upload<'a> {
    path: &'a std::path::Path,
    sha256: String,
}

impl Default for Request<'_> {
    fn default() -> Self {
        Self {
            bucket: None,
            key: None,
            query: &[],
            range: None,
            upload: None,
            max_bytes: MAX_BODY_BYTES,
        }
    }
}

impl<'a> Request<'a> {
    fn object(at: &'a S3Address) -> Self {
        Self {
            bucket: Some(&at.bucket),
            key: Some(&at.key),
            ..Self::default()
        }
    }
}

/// Send `request` signed for `region`, and return the response body. S3 error
/// responses carry the reason in XML.
///
/// A bucket outside the configured region answers 301/400 with its actual
/// region in the `x-amz-bucket-region` header (and `<Region>` in the body) —
/// retry once signed for that region, and leave it in `region`.
fn send(config: &S3Config, region: &mut String, request: &Request) -> Result<Vec<u8>> {
    let mut retried = false;
    loop {
        match send_once(config, region, request)? {
            S3Response::Ok(body) => return Ok(body),
            S3Response::Failed {
                refused,
                region_hint,
            } => {
                if !retried {
                    if let Some(actual) = region_hint.filter(|hint| hint != region) {
                        *region = actual;
                        retried = true;
                        continue;
                    }
                }
                return Err(refused.into());
            }
        }
    }
}

enum S3Response {
    Ok(Vec<u8>),
    Failed {
        refused: Refused,
        region_hint: Option<String>,
    },
}

fn send_once(config: &S3Config, region: &str, request: &Request) -> Result<S3Response> {
    let endpoint = parse_endpoint(&config.endpoint)?;
    let (host, mut path) = match request.bucket {
        Some(bucket) if endpoint.virtual_hosted => {
            anyhow::ensure!(
                !bucket.is_empty()
                    && bucket.split('.').all(|label| !label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
                "Invalid S3 bucket name"
            );
            (
                format!("{bucket}.{}", endpoint.host),
                format!("{}/", endpoint.prefix),
            )
        }
        Some(bucket) => (
            endpoint.host,
            format!("{}/{}", endpoint.prefix, uri_encode(bucket)),
        ),
        None => (endpoint.host, format!("{}/", endpoint.prefix)),
    };
    if let Some(key) = request.key {
        if !path.ends_with('/') {
            path.push('/');
        }
        // A key's slashes are part of the path; everything else is encoded.
        path.push_str(&uri_encode(key).replace("%2F", "/"));
    }
    let url = format!(
        "{}://{}{}{}",
        endpoint.scheme,
        host,
        path,
        encode_query(request.query)
    );
    let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let payload_hash = request
        .upload
        .as_ref()
        .map_or("UNSIGNED-PAYLOAD", |upload| &upload.sha256);
    let mut headers = vec![
        ("x-amz-content-sha256".to_string(), payload_hash.to_string()),
        ("x-amz-date".to_string(), amz_date.clone()),
    ];
    if let Some(range) = &request.range {
        headers.push(("range".to_string(), range.clone()));
    }
    if request.upload.is_some() {
        // The server's own check, for an object that arrived meanwhile.
        headers.push(("if-none-match".to_string(), "*".to_string()));
    }
    let mut signed = headers.clone();
    signed.push(("host".to_string(), host));
    let auth = sigv4_authorization(
        "s3",
        region,
        &config.key_id,
        &config.secret,
        if request.upload.is_some() {
            "PUT"
        } else {
            "GET"
        },
        &path,
        request.query,
        &signed,
        &amz_date,
        payload_hash,
    );
    headers.push(("authorization".to_string(), auth));

    static HTTP: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            // A bucket elsewhere answers 301 without saying where in a
            // `Location`, which the client would fail on; `send` reads the
            // region from it. A signed request is for one host anyway.
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into()
    });
    let mut response = match &request.upload {
        None => {
            let mut get = HTTP.get(&url);
            for (name, value) in &headers {
                get = get.header(name, value);
            }
            get.call()?
        }
        Some(upload) => {
            let mut put = HTTP.put(&url);
            for (name, value) in &headers {
                put = put.header(name, value);
            }
            // However long the file takes; only the answer is waited for
            // with a limit.
            put.config()
                .timeout_global(None)
                .timeout_recv_response(Some(Duration::from_secs(120)))
                .build()
                .send(&std::fs::File::open(upload.path)?)?
        }
    };
    let status = response.status();
    let region_hint = response
        .headers()
        .get("x-amz-bucket-region")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let limit = if status.is_success() {
        request.max_bytes
    } else {
        MAX_BODY_BYTES
    };
    let mut body = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit)
        .read_to_end(&mut body)?;
    if status.is_success() {
        return Ok(S3Response::Ok(body));
    }
    let body = String::from_utf8_lossy(&body);
    let parsed = quick_xml::de::from_str::<ErrorResponse>(&body).ok();
    let reason = parsed
        .as_ref()
        .and_then(|e| e.message.clone())
        .unwrap_or_else(|| body.chars().take(200).collect());
    Ok(S3Response::Failed {
        refused: Refused {
            status: status.as_u16(),
            message: trf(
                "error.s3.request_failed",
                &[&status.as_u16().to_string(), &reason],
            ),
        },
        region_hint: region_hint.or_else(|| parsed.and_then(|e| e.region)),
    })
}

fn format_query(query: &[(String, String)]) -> String {
    let mut params: Vec<_> = query
        .iter()
        .map(|(k, v)| (uri_encode(k), uri_encode(v)))
        .collect();
    params.sort_unstable();
    params
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode_query(query: &[(String, String)]) -> String {
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", format_query(query))
    }
}

/// RFC 3986 percent-encoding (unreserved chars pass through; `/` is encoded).
fn uri_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// AWS Signature Version 4, header-based auth. `headers` are the headers that
/// will be sent and signed (must include `host` and `x-amz-date`); they are
/// sorted internally. `payload_hash` is the hex SHA-256 of the body, or
/// `UNSIGNED-PAYLOAD` for S3 HTTPS requests.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sigv4_authorization(
    service: &str,
    region: &str,
    key_id: &str,
    secret: &str,
    method: &str,
    path: &str,
    query: &[(String, String)],
    headers: &[(String, String)],
    amz_date: &str,
    payload_hash: &str,
) -> String {
    let date_stamp = &amz_date[..8];
    let scope = format!("{date_stamp}/{region}/{service}/aws4_request");

    let canonical_query = format_query(query);

    let mut signed: Vec<(String, String)> = headers.to_vec();
    signed.sort();
    let canonical_headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers: Vec<&str> = signed.iter().map(|(k, _)| k.as_str()).collect();
    let signed_headers = signed_headers.join(";");
    let canonical_request = format!(
        "{method}\n{path}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        canonical_query
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!(
        "AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

#[derive(serde::Deserialize)]
struct ListAllMyBucketsResult {
    #[serde(rename = "Buckets")]
    buckets: Option<Buckets>,
}

#[derive(serde::Deserialize)]
struct Buckets {
    #[serde(rename = "Bucket", default)]
    bucket: Vec<BucketEntry>,
}

#[derive(serde::Deserialize)]
struct BucketEntry {
    #[serde(rename = "Name")]
    name: String,
}

#[derive(serde::Deserialize)]
struct ListBucketResult {
    #[serde(rename = "CommonPrefixes", default)]
    common_prefixes: Vec<CommonPrefixes>,
    #[serde(rename = "Contents", default)]
    contents: Vec<Contents>,
    #[serde(rename = "IsTruncated", default)]
    is_truncated: bool,
    #[serde(rename = "NextContinuationToken")]
    next_continuation_token: Option<String>,
}

#[derive(serde::Deserialize)]
struct CommonPrefixes {
    #[serde(rename = "Prefix")]
    prefix: String,
}

#[derive(serde::Deserialize)]
struct Contents {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "Size")]
    size: i64,
}

#[derive(serde::Deserialize)]
struct ErrorResponse {
    #[serde(rename = "Message")]
    message: Option<String>,
    /// Bucket's actual region, present on 301 `PermanentRedirect` errors.
    #[serde(rename = "Region")]
    region: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> S3Config {
        S3Config {
            endpoint: "s3.amazonaws.com".to_string(),
            region: "us-east-1".to_string(),
            key_id: "AKIDEXAMPLE".to_string(),
            secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
        }
    }

    /// AWS's published SigV4 example (GET iam.amazonaws.com/?Action=ListUsers)
    /// pins the canonical-request/signature pipeline end to end.
    #[test]
    fn sigv4_matches_aws_documented_signature() {
        let query = vec![
            ("Action".to_string(), "ListUsers".to_string()),
            ("Version".to_string(), "2010-05-08".to_string()),
        ];
        let headers = vec![
            (
                "content-type".to_string(),
                "application/x-www-form-urlencoded; charset=utf-8".to_string(),
            ),
            ("host".to_string(), "iam.amazonaws.com".to_string()),
            ("x-amz-date".to_string(), "20150830T123600Z".to_string()),
        ];
        let auth = sigv4_authorization(
            "iam",
            "us-east-1",
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "GET",
            "/",
            &query,
            &headers,
            "20150830T123600Z",
            &sha256_hex(b""),
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, \
             Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
    }

    #[test]
    fn uri_encode_leaves_unreserved_and_encodes_rest() {
        assert_eq!(uri_encode("abc-DEF_019.~"), "abc-DEF_019.~");
        assert_eq!(uri_encode("a/b c+d"), "a%2Fb%20c%2Bd");
        assert_eq!(
            uri_encode("日志/文件.csv"),
            "%E6%97%A5%E5%BF%97%2F%E6%96%87%E4%BB%B6.csv"
        );
    }

    #[test]
    fn endpoint_parsing() {
        let aws = parse_endpoint("s3.amazonaws.com").unwrap();
        assert_eq!(aws.scheme, "https");
        assert_eq!(aws.host, "s3.amazonaws.com");
        assert!(aws.virtual_hosted);

        let proxy = parse_endpoint("https://amazonaws.com.local:443/s3").unwrap();
        assert!(!proxy.virtual_hosted);
        assert_eq!(
            (proxy.host.as_str(), proxy.prefix.as_str()),
            ("amazonaws.com.local", "/s3")
        );
        assert_eq!(
            format_query(&[("a".into(), "1".into()), ("{".into(), "1".into())]),
            "%7B=1&a=1"
        );

        let minio = parse_endpoint("http://localhost:9000/").unwrap();
        assert_eq!(minio.scheme, "http");
        assert_eq!(minio.host, "localhost:9000");
        assert!(!minio.virtual_hosted);
    }

    #[test]
    fn only_a_server_without_subdomains_needs_path_style() {
        for endpoint in [
            "http://localhost:9000",
            "127.0.0.1",
            "10.0.0.4:9000",
            "http://[::1]:9000",
        ] {
            assert!(needs_path_style(endpoint), "{endpoint}");
        }
        for endpoint in ["s3.amazonaws.com", "minio.example.com:9000", "ftp://x", ""] {
            assert!(!needs_path_style(endpoint), "{endpoint}");
        }
    }

    #[test]
    fn encode_query_builds_sorted_agnostic_pairs() {
        let query = vec![
            ("list-type".to_string(), "2".to_string()),
            ("prefix".to_string(), "a/b".to_string()),
        ];
        assert_eq!(encode_query(&query), "?list-type=2&prefix=a%2Fb");
        assert_eq!(encode_query(&[]), "");
    }

    #[test]
    fn parses_list_buckets_response() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
              <Buckets>
                <Bucket><Name>logs</Name><CreationDate>2024-01-01T00:00:00.000Z</CreationDate></Bucket>
                <Bucket><Name>data</Name><CreationDate>2024-01-02T00:00:00.000Z</CreationDate></Bucket>
              </Buckets>
            </ListAllMyBucketsResult>"#;
        let parsed: ListAllMyBucketsResult = quick_xml::de::from_str(xml).unwrap();
        let names: Vec<String> = parsed
            .buckets
            .unwrap()
            .bucket
            .into_iter()
            .map(|b| b.name)
            .collect();
        assert_eq!(names, vec!["logs", "data"]);
    }

    #[test]
    fn pagination_honors_capacity_and_stops_at_repeated_tokens() {
        let page = |count: usize| ListBucketResult {
            common_prefixes: vec![],
            contents: (0..count)
                .map(|i| Contents {
                    key: format!("item{i}"),
                    size: 1,
                })
                .collect(),
            is_truncated: true,
            next_continuation_token: Some("more".into()),
        };
        let mut pages = [page(MAX_LIST_ENTRIES - 1), page(3)].into_iter();
        let listing = list_pages("", |_| Ok(pages.next().unwrap())).unwrap();
        assert_eq!(listing.objects.len(), MAX_LIST_ENTRIES);
        let mut pages = [page(0), page(0)].into_iter();
        assert!(list_pages("", |_| Ok(pages.next().unwrap()))
            .unwrap()
            .objects
            .is_empty());
    }

    #[test]
    fn parses_list_objects_response() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
              <IsTruncated>false</IsTruncated>
              <Contents><Key>data/a.parquet</Key><Size>1024</Size></Contents>
              <Contents><Key>data/b.csv</Key><Size>20</Size></Contents>
              <CommonPrefixes><Prefix>data/raw/</Prefix></CommonPrefixes>
            </ListBucketResult>"#;
        let page: ListBucketResult = quick_xml::de::from_str(xml).unwrap();
        assert!(!page.is_truncated);
        assert_eq!(page.common_prefixes[0].prefix, "data/raw/");
        assert_eq!(page.contents.len(), 2);
        assert_eq!(page.contents[0].key, "data/a.parquet");
        assert_eq!(page.contents[0].size, 1024);
    }

    #[test]
    fn parses_error_response() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <Error><Code>SignatureDoesNotMatch</Code><Message>nope</Message></Error>"#;
        let parsed: ErrorResponse = quick_xml::de::from_str(xml).unwrap();
        assert_eq!(parsed.message.as_deref(), Some("nope"));
        assert_eq!(parsed.region, None);

        // 301 PermanentRedirect carries the bucket's actual region.
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <Error><Code>PermanentRedirect</Code><Message>redirect</Message><Region>ap-east-1</Region></Error>"#;
        let parsed: ErrorResponse = quick_xml::de::from_str(xml).unwrap();
        assert_eq!(parsed.region.as_deref(), Some("ap-east-1"));
    }

    /// A request's line and headers, and its body.
    type Asked = (String, Vec<u8>);

    /// Answer each request with the next of `answers`, and hand back what was
    /// asked.
    fn server(answers: Vec<&'static str>) -> (S3Config, std::thread::JoinHandle<Vec<Asked>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let config = S3Config {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            ..test_config()
        };
        let asked = std::thread::spawn(move || {
            answers
                .into_iter()
                .map(|answer| {
                    let (stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        reader.read_line(&mut head).unwrap();
                    }
                    let length = head
                        .to_lowercase()
                        .split("content-length: ")
                        .nth(1)
                        .map_or(0, |rest| rest.lines().next().unwrap().parse().unwrap());
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    reader.get_mut().write_all(answer.as_bytes()).unwrap();
                    (head, body)
                })
                .collect()
        });
        (config, asked)
    }

    const NOT_FOUND: &str = "HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n";
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const TAKEN: &str =
        "HTTP/1.1 412 Precondition Failed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    fn upload_file(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("ducklocal_{name}_{}", std::process::id()));
        std::fs::write(&path, b"ciphertext").unwrap();
        path
    }

    #[test]
    fn an_upload_is_signed_whole_and_only_for_a_new_object() {
        let path = upload_file("put");
        let at = S3Address::parse("s3://logs/a b/日志.parquet").unwrap();

        let (config, asked) = server(vec![NOT_FOUND, OK]);
        put_new_file(&config, &at, &path).unwrap();
        let asked = asked.join().unwrap();
        assert!(asked[0].0.contains("range: bytes=0-0\r\n"));
        let (head, body) = &asked[1];
        assert!(
            head.starts_with("PUT /logs/a%20b/%E6%97%A5%E5%BF%97.parquet "),
            "{head}"
        );
        assert!(head.contains("if-none-match: *\r\n"), "{head}");
        assert!(head.contains(&format!(
            "x-amz-content-sha256: {}\r\n",
            sha256_hex(b"ciphertext")
        )));
        assert!(head.contains("SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date,"));
        assert_eq!(body, b"ciphertext");

        // There already: nothing is sent.
        let (config, asked) = server(vec![OK]);
        let error = put_new_file(&config, &at, &path).unwrap_err().to_string();
        assert!(error.contains("s3://logs/a b/日志.parquet"), "{error}");
        assert_eq!(asked.join().unwrap().len(), 1);
        // It arrived in between: the server's answer says the same.
        let (config, asked) = server(vec![NOT_FOUND, TAKEN]);
        assert_eq!(
            put_new_file(&config, &at, &path).unwrap_err().to_string(),
            error
        );
        asked.join().unwrap();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_upload_goes_to_the_region_the_bucket_is_in() {
        let path = upload_file("region");
        let at = S3Address::parse("s3://logs/a.parquet").unwrap();
        let moved = "HTTP/1.1 301 Moved\r\nx-amz-bucket-region: ap-east-1\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n";
        let (config, asked) = server(vec![moved, NOT_FOUND, OK]);
        put_new_file(&config, &at, &path).unwrap();
        let asked = asked.join().unwrap();
        assert!(asked[0].0.contains("/us-east-1/s3/"));
        assert!(asked[1].0.contains("/ap-east-1/s3/"));
        assert!(asked[2].0.starts_with("PUT ") && asked[2].0.contains("/ap-east-1/s3/"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_end_of_an_object_is_read_no_further_than_asked() {
        let (config, asked) = server(vec![
            "HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nConnection: close\r\n\r\n\
             0123456789",
        ]);
        let at = S3Address::parse("s3://logs/a.parquet").unwrap();
        assert_eq!(read_end(&config, &at, 10, 4).unwrap(), b"0123");
        let asked = asked.join().unwrap();
        assert!(asked[0].0.starts_with("GET /logs/a.parquet "));
        assert!(asked[0].0.contains("range: bytes=-10\r\n"));
    }

    #[test]
    fn an_address_names_a_bucket_and_a_file() {
        let at = S3Address::parse("s3://b/x/y.parquet").unwrap();
        assert_eq!((at.bucket.as_str(), at.key.as_str()), ("b", "x/y.parquet"));
        for other in ["", "b/x", "s3://b", "s3://b/", "s3:///x", "s3://b/x/"] {
            assert_eq!(S3Address::parse(other), None, "{other}");
        }
    }

    #[test]
    fn config_holds_credentials() {
        let config = test_config();
        assert_eq!(config.region, "us-east-1");
        assert!(!config.secret.is_empty());
    }
}
