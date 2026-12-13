//! AWS credentials and request signing for what talks to an AWS service by
//! name rather than through DuckDB: the Athena target (`compute::athena`).
//!
//! Credentials are found each time they are needed and never kept
//! (`docs/adr/0001-*`, decision 6): the environment, then the profile's
//! static keys, then its `credential_process`. There is no SSO sign-in and
//! no role assumption here; a profile that needs either names a
//! `credential_process` that does it.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};

pub(crate) struct Credentials {
    pub key_id: String,
    pub secret: String,
    pub token: Option<String>,
}

/// By hand, so a debug print or a log line cannot carry the key.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").finish_non_exhaustive()
    }
}

/// Where credentials are looked for: the process's own, or a test's.
pub(crate) struct Sources<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub read: &'a dyn Fn(&Path) -> Option<String>,
    /// Run a `credential_process` command line and return what it printed.
    pub run: &'a dyn Fn(&str) -> Result<String>,
    pub home: Option<PathBuf>,
}

/// The credentials AWS's own tools would use here, as far as this goes.
pub(crate) fn credentials() -> Result<Credentials> {
    credentials_from(&Sources {
        env: &|name| std::env::var(name).ok().filter(|value| !value.is_empty()),
        read: &|path| std::fs::read_to_string(path).ok(),
        run: &run_process,
        home: directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()),
    })
}

pub(crate) fn credentials_from(sources: &Sources<'_>) -> Result<Credentials> {
    let env = sources.env;
    if let (Some(key_id), Some(secret)) = (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
        return Ok(Credentials {
            key_id,
            secret,
            token: env("AWS_SESSION_TOKEN"),
        });
    }
    let profile = env("AWS_PROFILE").unwrap_or_else(|| "default".to_string());
    let file = |variable: &str, name: &str| {
        env(variable)
            .map(PathBuf::from)
            .or_else(|| Some(sources.home.as_ref()?.join(".aws").join(name)))
            .and_then(|path| (sources.read)(&path))
            .unwrap_or_default()
    };
    // The credentials file names a profile bare; the config file prefixes
    // every one but `default`.
    let shared = section(
        &file("AWS_SHARED_CREDENTIALS_FILE", "credentials"),
        &profile,
    );
    let config_name = if profile == "default" {
        profile.clone()
    } else {
        format!("profile {profile}")
    };
    let config = section(&file("AWS_CONFIG_FILE", "config"), &config_name);
    for keys in [&shared, &config] {
        let get = |name: &str| value(keys, name);
        if let (Some(key_id), Some(secret)) =
            (get("aws_access_key_id"), get("aws_secret_access_key"))
        {
            return Ok(Credentials {
                key_id,
                secret,
                token: get("aws_session_token"),
            });
        }
    }
    if let Some(command) = value(&config, "credential_process") {
        let printed = (sources.run)(&command)
            .map_err(|e| anyhow!("The credential_process of AWS profile {profile} failed: {e}"))?;
        return process_credentials(&printed)
            .map_err(|e| anyhow!("The credential_process of AWS profile {profile}: {e}"));
    }
    bail!(
        "No AWS credentials for profile {profile}: set AWS_ACCESS_KEY_ID and \
         AWS_SECRET_ACCESS_KEY, or give the profile keys or a credential_process. \
         DuckLocal does not sign in to SSO or assume a role itself"
    )
}

/// The `key = value` lines of `[name]` in an AWS config or credentials file.
fn section(text: &str, name: &str) -> Vec<(String, String)> {
    let mut inside = false;
    let mut found = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = header.split_whitespace().collect::<Vec<_>>().join(" ") == name;
        } else if let (true, Some((key, value))) = (inside, line.split_once('=')) {
            found.push((key.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    found
}

fn value(keys: &[(String, String)], name: &str) -> Option<String> {
    keys.iter()
        .find(|(key, value)| key == name && !value.is_empty())
        .map(|(_, value)| value.clone())
}

/// What a `credential_process` prints: AWS's version 1 document.
fn process_credentials(printed: &str) -> Result<Credentials> {
    let document: serde_json::Value =
        serde_json::from_str(printed).map_err(|_| anyhow!("it did not print JSON"))?;
    if document["Version"] != 1 {
        bail!("it printed a document that is not Version 1");
    }
    let text = |name: &str| document[name].as_str().map(str::to_string);
    match (text("AccessKeyId"), text("SecretAccessKey")) {
        (Some(key_id), Some(secret)) => Ok(Credentials {
            key_id,
            secret,
            token: text("SessionToken"),
        }),
        _ => bail!("it printed no AccessKeyId and SecretAccessKey"),
    }
}

/// Run `command` as the profile wrote it, through the platform's shell as
/// AWS's own tools do. What it prints to stderr goes to the terminal, where
/// a sign-in prompt belongs; it is never read here.
fn run_process(command: &str) -> Result<String> {
    let mut shell = if cfg!(windows) {
        let mut shell = std::process::Command::new("cmd");
        shell.arg("/C");
        shell
    } else {
        let mut shell = std::process::Command::new("sh");
        shell.arg("-c");
        shell
    };
    let output = shell
        .arg(command)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !output.status.success() {
        bail!("it ended with {}", output.status);
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// The headers that sign a request to `service` in `region` with
/// `credentials`, to send beside `headers` (lower-case names, which are
/// signed too). `host` is signed and is the client's to send.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign(
    credentials: &Credentials,
    service: &str,
    region: &str,
    method: &str,
    host: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, String)> {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let mut sent: Vec<(String, String)> = headers.to_vec();
    sent.push(("x-amz-date".to_string(), amz_date.clone()));
    if let Some(token) = &credentials.token {
        sent.push(("x-amz-security-token".to_string(), token.clone()));
    }
    let mut signed = sent.clone();
    signed.push(("host".to_string(), host.to_string()));
    let authorization = crate::storage::s3::sigv4_authorization(
        service,
        region,
        &credentials.key_id,
        &credentials.secret,
        method,
        path,
        &[],
        &signed,
        &amz_date,
        &crate::storage::s3::sha256_hex(body),
    );
    sent.push(("authorization".to_string(), authorization));
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(
        env: &[(&str, &str)],
        files: &[(&str, &str)],
        run: &dyn Fn(&str) -> Result<String>,
    ) -> Result<Credentials> {
        credentials_from(&Sources {
            env: &|name| {
                env.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            },
            read: &|path| {
                files
                    .iter()
                    .find(|(name, _)| path == Path::new("/home/ada/.aws").join(name))
                    .map(|(_, text)| text.to_string())
            },
            run,
            home: Some(PathBuf::from("/home/ada")),
        })
    }

    fn no_process(_: &str) -> Result<String> {
        panic!("no credential_process should run")
    }

    #[test]
    fn the_environment_comes_first() {
        let credentials = found(
            &[
                ("AWS_ACCESS_KEY_ID", "AKIDENV"),
                ("AWS_SECRET_ACCESS_KEY", "secret"),
                ("AWS_SESSION_TOKEN", "token"),
            ],
            &[(
                "credentials",
                "[default]\naws_access_key_id = AKIDFILE\naws_secret_access_key = other\n",
            )],
            &no_process,
        )
        .unwrap();
        assert_eq!(credentials.key_id, "AKIDENV");
        assert_eq!(credentials.token.as_deref(), Some("token"));
    }

    #[test]
    fn a_profile_is_read_from_the_file_that_names_it_its_way() {
        let files = [
            (
                "credentials",
                "# keys\n[default]\naws_access_key_id=AKIDDEFAULT\naws_secret_access_key=a\n\
                 [work]\naws_access_key_id = AKIDWORK\naws_secret_access_key = b\n",
            ),
            (
                "config",
                "[profile lake]\naws_access_key_id = AKIDLAKE\naws_secret_access_key = c\n\
                 aws_session_token = t\n",
            ),
        ];
        let key = |profile: &[(&str, &str)]| found(profile, &files, &no_process).unwrap().key_id;
        assert_eq!(key(&[]), "AKIDDEFAULT");
        assert_eq!(key(&[("AWS_PROFILE", "work")]), "AKIDWORK");
        assert_eq!(key(&[("AWS_PROFILE", "lake")]), "AKIDLAKE");
    }

    #[test]
    fn a_credential_process_is_run_and_its_document_read() {
        let files = [(
            "config",
            "[profile sso]\ncredential_process = get-keys --for sso\n",
        )];
        let credentials = found(&[("AWS_PROFILE", "sso")], &files, &|command| {
            assert_eq!(command, "get-keys --for sso");
            Ok(r#"{"Version": 1, "AccessKeyId": "ASIAPROC", "SecretAccessKey": "s", "SessionToken": "t"}"#.to_string())
        })
        .unwrap();
        assert_eq!(credentials.key_id, "ASIAPROC");
        assert_eq!(credentials.token.as_deref(), Some("t"));

        let error = found(&[("AWS_PROFILE", "sso")], &files, &|_| {
            Ok("please sign in".to_string())
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "The credential_process of AWS profile sso: it did not print JSON"
        );
    }

    #[test]
    fn no_credentials_says_what_would_be_read() {
        let error = found(&[("AWS_PROFILE", "nobody")], &[], &no_process).unwrap_err();
        let message = error.to_string();
        assert!(
            message.starts_with("No AWS credentials for profile nobody"),
            "{message}"
        );
        assert!(message.contains("credential_process"), "{message}");
    }

    #[test]
    fn debug_shows_no_key() {
        let credentials = Credentials {
            key_id: "AKIDSECRET".to_string(),
            secret: "hunter2".to_string(),
            token: Some("token".to_string()),
        };
        let shown = format!("{credentials:?}");
        assert!(
            !shown.contains("AKIDSECRET") && !shown.contains("hunter2"),
            "{shown}"
        );
    }

    /// The signature AWS documents for `GET iam.amazonaws.com/?Action=ListUsers`
    /// has a query; this request has none, so only its shape is checked here,
    /// and `s3::tests` holds the signing itself to AWS's example.
    #[test]
    fn a_signed_request_carries_its_date_token_and_authorization() {
        let credentials = Credentials {
            key_id: "AKIDEXAMPLE".to_string(),
            secret: "secret".to_string(),
            token: Some("token".to_string()),
        };
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-14T08:00:00Z")
            .unwrap()
            .to_utc();
        let headers = sign(
            &credentials,
            "athena",
            "us-east-1",
            "POST",
            "athena.us-east-1.amazonaws.com",
            "/",
            &[(
                "x-amz-target".to_string(),
                "AmazonAthena.GetWorkGroup".to_string(),
            )],
            b"{}",
            now,
        );
        let get = |name: &str| {
            headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
                .unwrap()
        };
        assert_eq!(get("x-amz-date"), "20261214T080000Z");
        assert_eq!(get("x-amz-security-token"), "token");
        let authorization = get("authorization");
        assert!(
            authorization.starts_with(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261214/us-east-1/athena/aws4_request, \
                 SignedHeaders=host;x-amz-date;x-amz-security-token;x-amz-target, Signature="
            ),
            "{authorization}"
        );
    }
}
