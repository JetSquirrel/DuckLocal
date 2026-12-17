//! Encrypted Parquet on S3: a result encrypted here and uploaded, and a file
//! in a bucket opened with its password.
//!
//! What leaves the machine is ciphertext. DuckDB writes the encrypted file to
//! the temporary folder, the salt goes in, and only then is it uploaded; S3
//! never sees the rows, the column names, the password or the key.
//!
//! A key is given to DuckDB under a name (`add_parquet_key`), and SQL refers
//! to the name, so query history, saved tabs and an agent reading the window
//! see no key. It lasts as long as the connection, as the S3 credentials do.
//!
//! Blocking functions; call via `smol::unblock` from UI code.

use anyhow::{anyhow, Result};
use duckdb::Connection;

use crate::compute::query::encrypted_export_of;
use crate::i18n::{tr, trf};
use crate::sql::literal;
use crate::storage::encrypted_parquet::{self, Key, Protection, Salt};
use crate::storage::s3::{self, S3Address, S3Config};

/// Encrypt the result of `sql` with `password` and upload it as `uri`, which
/// must not exist yet. The window's connection can read it afterwards.
pub fn upload(config: &S3Config, sql: &str, uri: &str, password: &str) -> Result<()> {
    let at = address(uri)?;
    if !uri.to_lowercase().ends_with(".parquet") {
        return Err(anyhow!(tr("error.encrypted.not_parquet")));
    }
    // Before the query runs, not after.
    if s3::object_exists(config, &at)? {
        return Err(anyhow!(trf("error.s3.object_exists", &[uri])));
    }
    let salt = Salt::random()?;
    let key = encrypted_parquet::derive(password, &salt)?;
    let file = TempFile::new(&salt);
    crate::compute::db::with_connection(|conn| write_of(conn, sql, &file.0, &salt, &key))?;
    s3::put_new_file(config, &at, &file.0)
}

/// How the Parquet file at `uri` is protected, from its last bytes.
pub fn protection(config: &S3Config, uri: &str) -> Result<Protection> {
    let at = address(uri)?;
    encrypted_parquet::protection_of(|from_end, max| s3::read_end(config, &at, from_end, max))
}

/// Whether this session has the file's key already.
pub fn is_unlocked(uri: &str, salt: &Salt) -> bool {
    crate::compute::db::with_connection(|conn| {
        Ok(conn
            .execute_batch(&format!("{} LIMIT 0", select_of(uri, salt)))
            .is_ok())
    })
    .unwrap_or(false)
}

/// Give the window's connection the key `password` makes, once it has opened
/// the file with it.
pub fn unlock(uri: &str, salt: &Salt, password: &str) -> Result<()> {
    let key = encrypted_parquet::derive(password, salt)?;
    crate::compute::db::with_connection(|conn| unlock_of(conn, uri, salt, &key))
}

/// The query that reads an encrypted file once it is unlocked.
pub fn select_sql(uri: &str, salt: &Salt) -> String {
    format!("{}\nLIMIT 100;", select_of(uri, salt))
}

fn select_of(uri: &str, salt: &Salt) -> String {
    format!(
        "SELECT *\nFROM read_parquet({}, encryption_config = {{footer_key: {}}})",
        literal(uri),
        literal(&salt.key_name())
    )
}

/// Whether a query failed for want of the key of a file DuckLocal encrypted:
/// saved SQL that names it, run before the file was unlocked this session.
pub fn is_locked_error(message: &str) -> bool {
    message.contains("No key with name \"ducklocal_")
}

fn address(uri: &str) -> Result<S3Address> {
    S3Address::parse(uri).ok_or_else(|| anyhow!(trf("error.encrypted.address", &[uri])))
}

fn write_of(
    conn: &Connection,
    sql: &str,
    path: &std::path::Path,
    salt: &Salt,
    key: &Key,
) -> Result<()> {
    add_key(conn, salt, key)?;
    encrypted_export_of(conn, sql, &path.to_string_lossy(), &salt.key_name())?;
    encrypted_parquet::write_salt(path, salt)
}

fn unlock_of(conn: &Connection, uri: &str, salt: &Salt, key: &Key) -> Result<()> {
    // Tried by value first: a wrong password must not take the place of a
    // key this session already has under the name.
    conn.execute_batch(&format!(
        "SELECT * FROM read_parquet({}, encryption_config = {{footer_key_value: unhex('{}')}}) \
         LIMIT 0",
        literal(uri),
        key.to_hex()
    ))
    .map_err(|error| {
        let message = error.to_string();
        if message.contains("AES tag") {
            return anyhow!(tr("error.encrypted.wrong_password"));
        }
        // DuckDB can quote the statement under its message, and this one
        // holds the key.
        let reason = message.lines().next().unwrap_or_default();
        anyhow!(reason.replace(&key.to_hex(), "…"))
    })?;
    add_key(conn, salt, key)
}

fn add_key(conn: &Connection, salt: &Salt, key: &Key) -> Result<()> {
    // The pragma takes 32 raw characters or base64, and only a constant.
    let encoded: String =
        conn.query_row("SELECT to_base64(unhex(?))", [key.to_hex()], |r| r.get(0))?;
    conn.execute_batch(&format!(
        "PRAGMA add_parquet_key({}, {})",
        literal(&salt.key_name()),
        literal(&encoded)
    ))
    .map_err(|_| anyhow!("DuckDB did not take the file's key"))
}

/// The encrypted file on its way to the bucket, removed however that ends.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(salt: &Salt) -> Self {
        Self(std::env::temp_dir().join(format!("{}.parquet", salt.key_name())))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::encrypted_parquet::derive;
    use std::io::{Read, Seek, SeekFrom};

    /// DuckDB encrypts with httpfs's OpenSSL, which a test machine may not
    /// have; its built-in cipher writes the same format.
    fn mem() -> Connection {
        let conn =
            Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
                .unwrap();
        conn.execute_batch("SET force_mbedtls_unsafe = true")
            .unwrap();
        conn
    }

    fn protection_at(path: &std::path::Path) -> Protection {
        encrypted_parquet::protection_of(|from_end, max| {
            let mut file = std::fs::File::open(path)?;
            file.seek(SeekFrom::End(-(from_end as i64)))?;
            let mut bytes = Vec::new();
            file.take(max as u64).read_to_end(&mut bytes)?;
            Ok(bytes)
        })
        .unwrap()
    }

    /// The whole of it but the network: one session writes, and another has
    /// only the file and the password.
    #[test]
    fn only_the_password_opens_what_was_written() {
        let salt = Salt::random().unwrap();
        let file = TempFile::new(&salt);
        let path = file.0.to_str().unwrap();
        write_of(
            &mem(),
            "SELECT range AS account_number, 'customer-' || range AS holder FROM range(5000) -- all",
            &file.0,
            &salt,
            &derive("correct horse", &salt).unwrap(),
        )
        .unwrap();

        let bytes = std::fs::read(&file.0).unwrap();
        for shown in ["customer-", "account_number", "holder", "DuckDB"] {
            assert!(
                !bytes.windows(shown.len()).any(|at| at == shown.as_bytes()),
                "{shown} is readable"
            );
        }

        let reader = mem();
        let Protection::Password(found) = protection_at(&file.0) else {
            panic!("no salt in the file");
        };
        assert_eq!(found, salt);
        let sql = select_sql(path, &found);
        let error = reader.execute_batch(&sql).unwrap_err().to_string();
        assert!(is_locked_error(&error), "{error}");
        assert!(reader
            .execute_batch(&format!("SELECT * FROM read_parquet('{path}')"))
            .is_err());

        let wrong = derive("correct horsf", &found).unwrap();
        let error = unlock_of(&reader, path, &found, &wrong).unwrap_err();
        assert_eq!(error.to_string(), tr("error.encrypted.wrong_password"));
        assert!(reader.execute_batch(&sql).is_err());

        let right = derive("correct horse", &found).unwrap();
        unlock_of(&reader, path, &found, &right).unwrap();
        let read = |sql: &str| -> (i64, String) {
            reader
                .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
        };
        let all = format!(
            "SELECT count(*), max(holder) FROM ({})",
            select_of(path, &found)
        );
        assert_eq!(read(&all), (5000, "customer-999".into()));
        // A wrong try later leaves the right key where it was.
        assert!(unlock_of(&reader, path, &found, &wrong).is_err());
        assert_eq!(read(&all).0, 5000);
    }

    /// Against a real S3 API, with httpfs's OpenSSL doing the encryption:
    ///
    /// ```text
    /// DUCKLOCAL_TEST_S3='ENDPOINT KEY_ID SECRET BUCKET' \
    ///     cargo test --bin ducklocal -- --ignored encrypted_upload_round_trip
    /// ```
    #[test]
    #[ignore = "needs an S3 server and the httpfs extension"]
    fn encrypted_upload_round_trip() {
        let env = std::env::var("DUCKLOCAL_TEST_S3").unwrap();
        let [endpoint, key_id, secret, bucket] = env.split(' ').collect::<Vec<_>>()[..] else {
            panic!("DUCKLOCAL_TEST_S3 is ENDPOINT KEY_ID SECRET BUCKET");
        };
        let config = S3Config {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            key_id: key_id.into(),
            secret: secret.into(),
        };
        let uri = format!(
            "s3://{bucket}/round trip/{}.parquet",
            Salt::random().unwrap().key_name()
        );
        let _guard = crate::compute::db::connection_guard();
        let connect = || {
            crate::compute::db::open_memory().unwrap();
            crate::compute::db::set_s3_secret(&config).unwrap();
        };

        connect();
        let sql = "SELECT range AS n, 'customer-' || range AS holder FROM range(200000)";
        upload(&config, sql, &uri, "correct horse").unwrap();
        assert!(
            upload(&config, sql, &uri, "correct horse").is_err(),
            "replaced"
        );

        // Another session: the keys of the first went with its connection.
        connect();
        let Protection::Password(salt) = protection(&config, &uri).unwrap() else {
            panic!("no salt in the uploaded file");
        };
        assert!(!is_unlocked(&uri, &salt));
        let error = unlock(&uri, &salt, "wrong horse").unwrap_err();
        assert_eq!(error.to_string(), tr("error.encrypted.wrong_password"));
        assert!(!is_unlocked(&uri, &salt));
        unlock(&uri, &salt, "correct horse").unwrap();
        assert!(is_unlocked(&uri, &salt));
        let (rows, last): (i64, String) = crate::compute::db::with_connection(|conn| {
            Ok(conn.query_row(
                &format!(
                    "SELECT count(*), max(holder) FROM ({})",
                    select_of(&uri, &salt)
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
        assert_eq!((rows, last.as_str()), (200_000, "customer-99999"));
        crate::compute::db::close().unwrap();
    }

    #[test]
    fn a_failure_never_shows_the_key() {
        let salt = Salt::random().unwrap();
        let key = derive("correct horse", &salt).unwrap();
        for path in ["/no/such/file.parquet", "s3://b/x.parquet"] {
            let error = unlock_of(&mem(), path, &salt, &key).unwrap_err();
            assert!(!format!("{error:?}").contains(&key.to_hex()), "{error:?}");
        }
        assert!(!select_sql("s3://b/x.parquet", &salt).contains(&key.to_hex()));
    }

    #[test]
    fn an_altered_file_does_not_open() {
        let salt = Salt::random().unwrap();
        let file = TempFile::new(&salt);
        let key = derive("correct horse", &salt).unwrap();
        write_of(&mem(), "FROM range(1000)", &file.0, &salt, &key).unwrap();
        let mut bytes = std::fs::read(&file.0).unwrap();
        bytes[40] ^= 1;
        std::fs::write(&file.0, bytes).unwrap();
        let conn = mem();
        let path = file.0.to_str().unwrap();
        let read = unlock_of(&conn, path, &salt, &key)
            .and_then(|()| Ok(conn.execute_batch(&select_of(path, &salt))?));
        assert!(read.is_err());
    }
}
