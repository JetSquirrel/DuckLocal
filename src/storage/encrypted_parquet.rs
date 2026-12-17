//! Parquet files only a password opens.
//!
//! DuckDB encrypts and decrypts the file itself (Parquet Modular Encryption,
//! AES-256-GCM: every page and the footer, so column names and statistics
//! too). It takes a key, not a password, and has nowhere to say how the key
//! came about. This module is the part in between:
//!
//! - [`derive`] turns a password and a random salt into the key with
//!   Argon2id. Whoever holds the bucket can guess passwords offline for as
//!   long as they like, so each guess is made to cost time and memory.
//! - [`write_salt`] puts the salt in the file, in the `key_metadata` field the
//!   Parquet format has for this, and [`protection_of`] reads it back. The
//!   file then needs nothing but the password, wherever it is copied. A salt
//!   is not a secret; it makes each file's key its own.
//!
//! The end of an encrypted file, which is all this reads or writes:
//!
//! ```text
//! … pages │ FileCryptoMetaData │ encrypted footer │ length of both │ "PARE"
//!           (plain, has the salt)
//! ```

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{anyhow, bail, ensure, Result};

/// What an encrypted Parquet file begins and ends with; a plain one has
/// `PAR1`.
const MAGIC: &[u8; 4] = b"PARE";
/// The length of the footer, and the magic.
const TAIL: usize = 8;
/// More than any `FileCryptoMetaData` DuckLocal writes.
const HEAD: usize = 512;

/// How the key was derived, ahead of the salt in `key_metadata`. A change to
/// the parameters below is a new version beside this one, or files written
/// before it stop opening.
const SCHEME: &str = "ducklocal:argon2id:v1:";
/// v1: 256 MiB, 3 passes, 4 lanes. Well above RFC 9106's 64 MiB profile; a
/// person waits for it once per file and session.
const MEMORY_KIB: u32 = 256 * 1024;
const PASSES: u32 = 3;
const LANES: u32 = 4;

/// The shortest password a file can be encrypted with.
pub const MIN_PASSWORD_CHARS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Salt([u8; 16]);

impl Salt {
    pub fn random() -> Result<Self> {
        let mut salt = [0; 16];
        getrandom::fill(&mut salt).map_err(|e| anyhow!("No random numbers: {e}"))?;
        Ok(Self(salt))
    }

    /// What DuckDB knows this file's key as. From the salt, so SQL that names
    /// it works again once the file is unlocked in a later session.
    pub fn key_name(&self) -> String {
        format!("ducklocal_{}", super::s3::hex(&self.0[..8]))
    }

    fn to_metadata(self) -> String {
        format!("{SCHEME}{}", super::s3::hex(&self.0))
    }

    fn from_metadata(metadata: &[u8]) -> Option<Self> {
        let hex = std::str::from_utf8(metadata).ok()?.strip_prefix(SCHEME)?;
        if hex.len() != 32 || !hex.is_ascii() {
            return None;
        }
        let mut salt = [0; 16];
        for (byte, digits) in salt.iter_mut().zip(hex.as_bytes().chunks(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
        }
        Some(Self(salt))
    }
}

/// A file's AES-256 key.
pub struct Key([u8; 32]);

impl Key {
    pub fn to_hex(&self) -> String {
        super::s3::hex(&self.0)
    }
}

/// By hand, so a debug print or a log line cannot carry the key.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

/// The key `password` makes with `salt`. Slow on purpose.
pub fn derive(password: &str, salt: &Salt) -> Result<Key> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let mut key = [0; 32];
    Params::new(MEMORY_KIB, PASSES, LANES, Some(key.len()))
        .and_then(|params| {
            Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(
                password.as_bytes(),
                &salt.0,
                &mut key,
            )
        })
        .map_err(|e| anyhow!("Could not derive a key: {e}"))?;
    Ok(Key(key))
}

/// Who can open a Parquet file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    /// Anyone who can read it.
    None,
    /// Whoever knows the password this salt goes with.
    Password(Salt),
    /// Encrypted by something other than DuckLocal, with a key it cannot
    /// work out.
    OtherKey,
}

/// How the file behind `read_end` is protected. `read_end(from_end, max)`
/// answers up to `max` bytes, starting `from_end` before the file's end.
pub fn protection_of(
    mut read_end: impl FnMut(u64, usize) -> Result<Vec<u8>>,
) -> Result<Protection> {
    let tail = read_end(TAIL as u64, TAIL)?;
    if tail.len() != TAIL || &tail[4..] != MAGIC {
        return Ok(Protection::None);
    }
    let footer = u32::from_le_bytes(tail[..4].try_into().expect("four bytes"));
    let head = read_end(u64::from(footer) + TAIL as u64, HEAD)?;
    Ok(CryptoMetadata::parse(&head)
        .ok()
        .and_then(|metadata| Salt::from_metadata(metadata.key_metadata?))
        .map_or(Protection::OtherKey, Protection::Password))
}

/// Put `salt` in the encrypted Parquet file at `path`, which DuckDB has just
/// written. Only the end of the file moves: every offset in the footer counts
/// from the start.
pub fn write_salt(path: &Path, salt: &Salt) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    let size = file.metadata()?.len();
    let mut tail = [0; TAIL];
    file.seek(SeekFrom::End(-(TAIL as i64)))?;
    file.read_exact(&mut tail)?;
    ensure!(&tail[4..] == MAGIC, "Not an encrypted Parquet file");
    let length = u64::from(u32::from_le_bytes(tail[..4].try_into().expect("four")));
    let start = size
        .checked_sub(length + TAIL as u64)
        .ok_or_else(|| anyhow!("Encrypted Parquet footer is larger than the file"))?;

    let mut footer = vec![0; length as usize];
    file.seek(SeekFrom::Start(start))?;
    file.read_exact(&mut footer)?;
    let metadata = CryptoMetadata::parse(&footer)?;
    ensure!(
        metadata.key_metadata.is_none() && metadata.last_field == ALGORITHM_FIELD,
        "The encrypted Parquet file already says how its key is found"
    );
    let value = salt.to_metadata();
    let mut field = vec![
        ((KEY_METADATA_FIELD - ALGORITHM_FIELD) << 4) as u8 | BINARY,
        u8::try_from(value.len()).expect("under 128, so one varint byte"),
    ];
    field.extend_from_slice(value.as_bytes());
    footer.splice(metadata.stop..metadata.stop, field);

    let length = u32::try_from(footer.len())?;
    file.seek(SeekFrom::Start(start))?;
    file.write_all(&footer)?;
    file.write_all(&length.to_le_bytes())?;
    file.write_all(MAGIC)?;
    file.sync_all()?;
    Ok(())
}

const ALGORITHM_FIELD: i16 = 1;
const KEY_METADATA_FIELD: i16 = 2;

// Thrift compact protocol types, the ones `FileCryptoMetaData` is made of.
const TRUE: u8 = 1;
const FALSE: u8 = 2;
const BINARY: u8 = 8;
const STRUCT: u8 = 12;

/// The Thrift struct in front of an encrypted footer.
struct CryptoMetadata<'a> {
    key_metadata: Option<&'a [u8]>,
    last_field: i16,
    /// Where its closing byte is: a field added goes here.
    stop: usize,
}

impl<'a> CryptoMetadata<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut reader = Compact { bytes, at: 0 };
        let mut key_metadata = None;
        let last_field = reader.fields(0, &mut |field, value| {
            if field == KEY_METADATA_FIELD {
                key_metadata = Some(value);
            }
        })?;
        Ok(Self {
            key_metadata,
            last_field,
            stop: reader.at - 1,
        })
    }
}

struct Compact<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Compact<'a> {
    fn byte(&mut self) -> Result<u8> {
        let byte = *self
            .bytes
            .get(self.at)
            .ok_or_else(|| anyhow!("Encrypted Parquet metadata ends early"))?;
        self.at += 1;
        Ok(byte)
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("Encrypted Parquet metadata holds an endless number")
    }

    /// Read one struct through its closing byte, handing its binary fields to
    /// `binary`, and answer its last field's number.
    fn fields(&mut self, depth: usize, binary: &mut dyn FnMut(i16, &'a [u8])) -> Result<i16> {
        // The file may come from anywhere: no recursion it gets to choose.
        ensure!(depth < 4, "Encrypted Parquet metadata is nested too deep");
        let mut field = 0i16;
        loop {
            let header = self.byte()?;
            if header == 0 {
                return Ok(field);
            }
            field = match header >> 4 {
                0 => {
                    let id = self.varint()?;
                    i16::try_from((id >> 1) as i64 ^ -((id & 1) as i64))?
                }
                delta => field
                    .checked_add(i16::from(delta))
                    .ok_or_else(|| anyhow!("Encrypted Parquet metadata has too many fields"))?,
            };
            match header & 0x0f {
                TRUE | FALSE => {}
                BINARY => {
                    let length = usize::try_from(self.varint()?)?;
                    let value = self
                        .at
                        .checked_add(length)
                        .and_then(|end| self.bytes.get(self.at..end))
                        .ok_or_else(|| anyhow!("Encrypted Parquet metadata ends early"))?;
                    self.at += length;
                    binary(field, value);
                }
                STRUCT => {
                    self.fields(depth + 1, &mut |_, _| {})?;
                }
                other => bail!("Encrypted Parquet metadata holds an unknown type {other}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `read_end` over bytes in memory.
    fn end_of(bytes: &[u8]) -> impl FnMut(u64, usize) -> Result<Vec<u8>> + '_ {
        |from_end, max| {
            let start = bytes.len().saturating_sub(from_end as usize);
            Ok(bytes[start..].iter().take(max).copied().collect())
        }
    }

    fn file(metadata: &[u8]) -> Vec<u8> {
        let footer = [metadata, b"ciphertext"].concat();
        let length = (footer.len() as u32).to_le_bytes();
        [b"PAREpages".as_slice(), &footer, &length, MAGIC].concat()
    }

    /// What DuckDB writes: the algorithm, `AES_GCM_V1`, with nothing set.
    const PLAIN: &[u8] = &[0x1c, 0x1c, 0, 0, 0];

    #[test]
    fn a_salt_written_is_the_salt_read() {
        // A later DuckDB that fills in `aad_file_unique` is read too.
        let with_aad: &[u8] = &[0x1c, 0x1c, 0x28, 2, 7, 7, 0, 0, 0];
        for metadata in [PLAIN, with_aad] {
            let path = std::env::temp_dir().join(format!(
                "ducklocal_salt_{}_{}",
                std::process::id(),
                metadata.len()
            ));
            std::fs::write(&path, file(metadata)).unwrap();
            let salt = Salt::random().unwrap();
            write_salt(&path, &salt).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(
                protection_of(end_of(&bytes)).unwrap(),
                Protection::Password(salt)
            );
            assert!(bytes.starts_with(b"PAREpages"));
            assert!(bytes[..bytes.len() - TAIL].ends_with(b"ciphertext"));
            assert!(write_salt(&path, &salt).is_err(), "a second salt");
            std::fs::remove_file(&path).ok();
        }
    }

    #[test]
    fn other_files_are_told_apart() {
        let plain = b"PAR1pages\x01\0\0\0PAR1";
        assert_eq!(protection_of(end_of(plain)).unwrap(), Protection::None);
        assert_eq!(protection_of(end_of(b"a,b")).unwrap(), Protection::None);
        for metadata in [
            PLAIN,
            // Someone else's `key_metadata`, and bytes that are no Thrift.
            &[0x1c, 0x1c, 0, 0, 0x18, 2, b'h', b'i', 0],
            &[0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c, 0x1c],
            &[0x18, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
        ] {
            assert_eq!(
                protection_of(end_of(&file(metadata))).unwrap(),
                Protection::OtherKey
            );
        }
        // A footer length past the start of the file.
        let mut long = file(PLAIN);
        let at = long.len() - TAIL;
        long[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(protection_of(end_of(&long)).unwrap(), Protection::OtherKey);
    }

    /// Files in people's buckets depend on this exact value: a change to the
    /// parameters, or to the crate, that moves it locks them out.
    #[test]
    fn the_v1_key_never_changes() {
        let salt = Salt(*b"0123456789abcdef");
        let key = derive("correct horse battery staple", &salt).unwrap();
        assert_eq!(
            key.to_hex(),
            "c9c84606b18eadd511d0a96b2c53d689ff65ba4176247c654183a987e080a0a2"
        );
        assert_ne!(
            key.to_hex(),
            derive("Correct horse battery staple", &salt)
                .unwrap()
                .to_hex()
        );
        assert_eq!(format!("{key:?}"), "Key(…)");
        assert_eq!(salt.key_name(), "ducklocal_3031323334353637");
    }
}
