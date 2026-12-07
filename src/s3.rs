//! S3 bucket/object listing over HTTPS with SigV4 signing (blocking; call via `smol::unblock`).

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{anyhow, Result};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::i18n::trf;

const MAX_LIST_ENTRIES: usize = 1000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Shared HTTP agent: explicit timeouts, status codes inspected directly, and redirects disabled
/// so 301 region redirects are re-signed rather than followed with stale credentials.
static HTTP_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .build()
        .into()
});

/// Session-scoped in-memory S3 credentials (never written to disk).
#[derive(Clone)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub key_id: String,
    pub secret: String,
}

impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("key_id", &self.key_id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct S3Object {
    pub key: String,
    pub size: i64,
}

#[derive(Clone, Debug, Default)]
pub struct S3Listing {
    pub prefixes: Vec<String>,
    pub objects: Vec<S3Object>,
    pub truncated: bool,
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
    let mut listing = S3Listing::default();
    let mut token: Option<String> = None;
    let mut seen_tokens = std::collections::HashSet::new();
    loop {
        let mut query = vec![
            ("list-type".to_string(), "2".to_string()),
            ("delimiter".to_string(), "/".to_string()),
            ("prefix".to_string(), prefix.to_string()),
            ("max-keys".to_string(), "1000".to_string()),
        ];
        if let Some(token) = &token {
            query.push(("continuation-token".to_string(), token.clone()));
        }
        let body = s3_get(config, Some(bucket), &query)?;
        let page: ListBucketResult = quick_xml::de::from_str(&body)?;
        let remaining = MAX_LIST_ENTRIES - listing.prefixes.len() - listing.objects.len();
        let prefixes = page.common_prefixes.into_iter().map(|p| p.prefix);
        let objects = page.contents.into_iter().filter(|c| c.key != prefix);
        let added = prefixes.len().min(remaining);
        listing.truncated |= prefixes.len() > remaining;
        listing.prefixes.extend(prefixes.take(added));
        for (i, object) in objects.enumerate() {
            if i == remaining - added {
                listing.truncated = true;
                break;
            }
            listing.objects.push(object);
        }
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
            listing.truncated = true;
            break;
        }
    }
    listing.prefixes.sort();
    Ok(listing)
}

struct Endpoint {
    scheme: &'static str,
    host: String,
    virtual_hosted: bool,
}

fn parse_endpoint(raw: &str) -> Endpoint {
    let (scheme, rest) = match raw.split_once("://") {
        Some((s, rest)) if s.eq_ignore_ascii_case("http") => ("http", rest),
        Some((_, rest)) => ("https", rest),
        None => ("https", raw),
    };
    let host = rest.trim_end_matches('/').to_string();
    let virtual_hosted = host.to_ascii_lowercase().contains("amazonaws.com");
    Endpoint {
        scheme,
        host,
        virtual_hosted,
    }
}

fn request_target(endpoint: &Endpoint, bucket: Option<&str>) -> (String, String) {
    match bucket {
        Some(b) if endpoint.virtual_hosted => (format!("{b}.{}", endpoint.host), "/".into()),
        Some(b) => (endpoint.host.clone(), format!("/{}", uri_encode(b))),
        None => (endpoint.host.clone(), "/".into()),
    }
}

/// Signed GET against `bucket` (`None` = ListBuckets); retries once on a region redirect hint.
fn s3_get(config: &S3Config, bucket: Option<&str>, query: &[(String, String)]) -> Result<String> {
    let endpoint = parse_endpoint(&config.endpoint);
    let (host, path) = request_target(&endpoint, bucket);
    let url = format!("{}://{host}{path}{}", endpoint.scheme, encode_query(query));
    let mut region = config.region.clone();
    for attempt in 0..2 {
        let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let (payload_hash, auth) = sign_s3_get(
            &region,
            &config.key_id,
            &config.secret,
            &host,
            &path,
            query,
            &amz_date,
        );
        let mut response = HTTP_AGENT
            .get(&url)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Authorization", &auth)
            .call()?;
        let status = response.status();
        let region_hint = response
            .headers()
            .get("x-amz-bucket-region")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = response.body_mut().read_to_string()?;
        if status.is_success() {
            return Ok(body);
        }
        let parsed = quick_xml::de::from_str::<ErrorResponse>(&body).ok();
        if attempt == 0 {
            if let Some(actual) = region_hint
                .or_else(|| parsed.as_ref().and_then(|e| e.region.clone()))
                .filter(|hint| *hint != region)
            {
                region = actual;
                continue;
            }
        }
        let reason = parsed
            .and_then(|e| e.message)
            .unwrap_or_else(|| body.chars().take(200).collect());
        return Err(anyhow!(trf(
            "error.s3.request_failed",
            &[&status.as_u16().to_string(), &reason],
        )));
    }
    unreachable!()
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sign_s3_get(
    region: &str,
    key_id: &str,
    secret: &str,
    host: &str,
    path: &str,
    query: &[(String, String)],
    amz_date: &str,
) -> (String, String) {
    let payload_hash = sha256_hex(b"");
    let headers = [
        ("host".to_string(), host.to_string()),
        ("x-amz-content-sha256".to_string(), payload_hash.clone()),
        ("x-amz-date".to_string(), amz_date.to_string()),
    ];
    let auth = sigv4_authorization(
        "s3",
        region,
        key_id,
        secret,
        "GET",
        path,
        query,
        &headers,
        amz_date,
        &payload_hash,
    );
    (payload_hash, auth)
}

#[allow(clippy::too_many_arguments)]
fn sigv4_authorization(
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

    let mut signed = headers.to_vec();
    signed.sort();
    let canonical_headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = signed
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{method}\n{path}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        format_query(query)
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let k_signing = [
        date_stamp.as_bytes(),
        region.as_bytes(),
        service.as_bytes(),
        b"aws4_request",
    ]
    .into_iter()
    .fold(format!("AWS4{secret}").into_bytes(), |k, data| {
        hmac_sha256(&k, data)
    });
    let signature = hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={key_id}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListAllMyBucketsResult {
    buckets: Option<Buckets>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Buckets {
    #[serde(default)]
    bucket: Vec<BucketEntry>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct BucketEntry {
    name: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ListBucketResult {
    #[serde(default)]
    common_prefixes: Vec<CommonPrefixes>,
    #[serde(default)]
    contents: Vec<S3Object>,
    #[serde(default)]
    is_truncated: bool,
    next_continuation_token: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CommonPrefixes {
    prefix: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorResponse {
    message: Option<String>,
    region: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_query_orders_encoded_keys_and_values() {
        let params = [
            ("a".into(), "z".into()),
            ("{".into(), "1".into()),
            ("a".into(), "{".into()),
        ];
        assert_eq!(format_query(&params), "%7B=1&a=%7B&a=z");
    }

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
        let aws = parse_endpoint("s3.amazonaws.com");
        assert_eq!(aws.scheme, "https");
        assert_eq!(aws.host, "s3.amazonaws.com");
        assert!(aws.virtual_hosted);

        let minio = parse_endpoint("http://localhost:9000/");
        assert_eq!(minio.scheme, "http");
        assert_eq!(minio.host, "localhost:9000");
        assert!(!minio.virtual_hosted);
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

    #[test]
    fn config_holds_credentials() {
        let config = test_config();
        assert_eq!(config.region, "us-east-1");
        assert!(!config.secret.is_empty());
    }

    #[test]
    fn config_debug_redacts_secret() {
        let config = test_config();
        let rendered = format!("{config:?}");
        assert!(!rendered.contains(&config.secret), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(rendered.contains(&config.key_id), "{rendered}");
    }

    #[test]
    fn sign_s3_get_uses_empty_payload_hash_and_signs_content_sha256() {
        let (payload_hash, auth) = sign_s3_get(
            "us-east-1",
            "AKIDEXAMPLE",
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "localhost:9000",
            "/my-bucket",
            &[("list-type".to_string(), "2".to_string())],
            "20150830T123600Z",
        );
        assert_eq!(
            payload_hash,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(
            auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date,"),
            "{auth}"
        );
    }

    #[test]
    fn endpoint_parsing_is_case_insensitive_and_encodes_path_style_bucket() {
        let http = parse_endpoint("HTTP://localhost:9000/");
        assert_eq!(http.scheme, "http");
        assert_eq!(http.host, "localhost:9000");
        assert!(!http.virtual_hosted);
        assert_eq!(
            request_target(&http, Some("my bucket/a")),
            ("localhost:9000".to_string(), "/my%20bucket%2Fa".to_string())
        );

        let aws = parse_endpoint("HTTPS://S3.US-EAST-1.AMAZONAWS.COM/");
        assert_eq!(aws.scheme, "https");
        assert!(aws.virtual_hosted);
    }

    #[test]
    fn list_objects_sends_signed_sha256_and_exposes_truncation() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"<?xml version="1.0" encoding="UTF-8"?>
                <ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
                  <IsTruncated>true</IsTruncated>
                  <Contents><Key>a.parquet</Key><Size>12</Size></Contents>
                </ListBucketResult>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            req
        });

        let config = S3Config {
            endpoint: format!("HTTP://{addr}"),
            region: "us-east-1".to_string(),
            key_id: "AKIDEXAMPLE".to_string(),
            secret: "SECRET".to_string(),
        };
        let listing = list_objects(&config, "my bucket", "").unwrap();
        let request = server.join().unwrap();

        assert!(listing.truncated);
        assert_eq!(listing.objects.len(), 1);
        assert!(request.starts_with("GET /my%20bucket?"), "{request}");
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains(
                "x-amz-content-sha256: e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
            ),
            "{request}"
        );
        assert!(
            request.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date,"),
            "{request}"
        );
    }
}
