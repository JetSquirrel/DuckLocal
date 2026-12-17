# Encrypted files on S3

Encrypt a query's result on your machine, keep it in a bucket, and read it back only with the same password. S3, and anyone else who can read the bucket, has only ciphertext.

## Use it

1. Configure S3 (Open data → S3).
2. Run a query, then **Export → Encrypt and upload to S3…**. Give an address such as `s3://bucket/path/export.parquet` and a password, twice.
3. To read it, on this machine or another, click the file under S3 in the sidebar and enter the password. The query that reads it goes into the editor.

A file stays unlocked for the database connection it was unlocked in. A saved query that names it works again once you have unlocked the file.

**There is no way back from a forgotten password.** DuckLocal doesn't store it, and nobody can reset it.

## What it protects

| | |
|---|---|
| Hidden from the bucket | Rows, column names and types, row counts, statistics |
| Still visible | The object's name, its size, when it was uploaded, roughly how it is divided into pages, and that DuckLocal encrypted it |
| A changed byte | Reading that part fails rather than returning wrong data |
| Not detected | Someone who can write to the bucket putting back an older file encrypted with the same password, deleting the file, or exchanging encrypted blocks of one file |
| Password guessing | Whoever has the file can try passwords on their own machine. Each try costs 256 MiB of memory and about a third of a second, so a long passphrase holds and a common password doesn't |

While a file is unlocked, its key is in DuckDB's memory, and any SQL in that session can read the file: a dashboard's, or an agent's through `open --run`. The SQL holds the key's name and never the key, so history, saved tabs and `open --state` don't have it either. A query on the way to being exported can spill rows to DuckDB's temporary folder, unencrypted, on your own disk.

## Limits

- One upload takes a file of up to 5 GB.
- An upload never replaces a file that is already there.
- Every file has a key of its own, so a glob over several encrypted files doesn't work, even with one password. Unlock each, and `UNION ALL` them.
- Athena and other services can't read these files.
- The command line can't encrypt or unlock.

## The format

An ordinary encrypted Parquet file ([Parquet Modular Encryption](https://github.com/apache/parquet-format/blob/master/Encryption.md), `AES_GCM_V1`, footer encrypted, one 256-bit key), written by DuckDB. The key is Argon2id version 1.3 of the password in UTF-8, with 256 MiB, 3 passes, 4 lanes and a random 16-byte salt. The salt is in the file's `key_metadata`, in the clear, as `ducklocal:argon2id:v1:` and 32 hexadecimal digits.

So you can read one without DuckLocal. With OpenSSL 3.2 or later and the DuckDB CLI:

```bash
salt=$(grep -a -o 'ducklocal:argon2id:v1:[0-9a-f]\{32\}' export.parquet | cut -d: -f4)
key=$(openssl kdf -keylen 32 -kdfopt pass:"YOUR PASSWORD" -kdfopt hexsalt:$salt \
  -kdfopt iter:3 -kdfopt memcost:262144 -kdfopt lanes:4 ARGON2ID | tr -d ':\n')
duckdb -c "FROM read_parquet('export.parquet', encryption_config = {footer_key_value: unhex('$key')})"
```
