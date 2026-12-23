//! The databases attached beside the open one: attached on request,
//! registered in the history store so every later connection attaches them
//! too, and detached again. Blocking; call via `smol::unblock`.

use duckdb::Connection;

use crate::i18n::trf;

/// Blocking: attach the database at `path` beside the open one, registering
/// it so every later connection attaches it too. Answers its alias.
pub(crate) fn attach_database(path: &str, read_only: bool) -> anyhow::Result<String> {
    let expanded = crate::storage::files::expand_tilde(path.trim());
    // A database that does not exist yet is created by the attach, so it has
    // no canonical path to resolve; it still needs an absolute one, or the
    // registration would mean another file from another working directory.
    let path = crate::storage::sources::canonical_file_path(&expanded)
        .or_else(|_| std::path::absolute(&expanded).map(|p| p.to_string_lossy().into_owned()))?;
    crate::compute::db::with_connection(|conn| {
        let registered = crate::storage::history::attached_databases()?;
        let open = open_databases(conn)?;
        if let Some(alias) = database_at(&open, &path) {
            anyhow::bail!(trf("error.database_already_attached", &[alias]));
        }
        // Keep the alias it had, so SQL written against it still runs.
        let same_path = |stored: &str| {
            crate::storage::files::same_file(
                std::path::Path::new(&crate::storage::files::expand_tilde(stored)),
                std::path::Path::new(&path),
            )
        };
        let alias = match registered.iter().find(|d| same_path(&d.path)) {
            Some(known) if !database_named(&open, &known.alias) => known.alias.clone(),
            _ => {
                let reserved: Vec<String> = registered
                    .iter()
                    .filter(|d| !same_path(&d.path))
                    .map(|d| d.alias.clone())
                    .collect();
                crate::compute::db::database_alias_of(conn, &path, &reserved)?
            }
        };
        let attachment = crate::compute::db::DatabaseAttachment {
            path: path.clone(),
            alias,
            read_only,
        };
        crate::compute::db::attach_database_of(conn, &attachment)?;
        let result = crate::storage::history::register_attached_database(
            &crate::storage::history::AttachedDatabase {
                path: attachment.path,
                alias: attachment.alias.clone(),
                read_only: attachment.read_only,
            },
        );
        if let Err(error) = result {
            crate::compute::db::detach_database_of(conn, &attachment.alias).map_err(
                |rollback| anyhow::anyhow!("{error}; could not undo attachment: {rollback}"),
            )?;
            return Err(error);
        }
        Ok(attachment.alias)
    })
}

/// Blocking: detach a database and forget its registration, so it does not
/// come back with the next connection.
pub(crate) fn detach_database(alias: &str) -> anyhow::Result<()> {
    crate::compute::db::with_connection(|conn| {
        crate::storage::history::with_connection(|registry| {
            let tx = registry.unchecked_transaction()?;
            crate::storage::history::remove_attached_database_of(&tx, alias)?;
            let attachment = conn.query_row(
                "SELECT path, database_name, readonly FROM duckdb_databases() WHERE lower(database_name) = lower(?1) AND NOT internal",
                [alias],
                |r| Ok(crate::compute::db::DatabaseAttachment { path: r.get::<_, Option<String>>(0)?.unwrap_or_else(|| ":memory:".into()), alias: r.get(1)?, read_only: r.get(2)? }),
            )?;
            let current: String = conn.query_row("SELECT current_database()", [], |r| r.get(0))?;
            crate::compute::db::detach_database_of(conn, alias)?;
            if let Err(error) = tx.commit() {
                crate::compute::db::attach_database_of(conn, &attachment)?;
                if current.eq_ignore_ascii_case(alias) {
                    conn.execute_batch(&format!("USE {}", crate::sql::ident(&current)))?;
                }
                return Err(error.into());
            }
            Ok(())
        })
    })
}

/// Blocking: attach every registered database into the current connection.
/// One whose file is gone is skipped quietly and keeps its registration —
/// attaching it would create an empty database in its place — and so is one
/// that is already open, as the main database or otherwise.
///
/// With no history store open there is nothing registered to read, which the
/// launch has said by then.
pub(crate) fn reattach_registered_databases() -> Vec<String> {
    if !crate::storage::history::is_open() {
        return Vec::new();
    }
    crate::compute::db::with_connection(|conn| {
        let registered = crate::storage::history::attached_databases()?;
        if registered.is_empty() {
            return Ok(Vec::new());
        }
        let mut open = open_databases(conn)?;
        Ok(registered
            .into_iter()
            .filter_map(|database| {
                restore_database(conn, &mut open, database)
                    .err()
                    .map(|e| e.to_string())
            })
            .collect())
    })
    .unwrap_or_else(|error| vec![error.to_string()])
}

/// The database already open on the file at `path`, if any.
fn restore_database(
    conn: &Connection,
    open: &mut Vec<(String, Option<String>)>,
    database: crate::storage::history::AttachedDatabase,
) -> anyhow::Result<()> {
    let path = registered_path(&database.path)?;
    if !std::path::Path::new(&path).exists() || database_at(open, &path).is_some() {
        return Ok(());
    }
    if database_named(open, &database.alias) {
        anyhow::bail!(trf(
            "error.database_alias_taken",
            &[&database.path, &database.alias]
        ));
    }
    let attachment = crate::compute::db::DatabaseAttachment {
        path,
        alias: database.alias,
        read_only: database.read_only,
    };
    crate::compute::db::attach_database_of(conn, &attachment)?;
    open.push((
        attachment.alias,
        Some(canonical_database_path(&attachment.path)),
    ));
    Ok(())
}

fn canonical_database_path(path: &str) -> String {
    crate::storage::sources::canonical_file_path(path).unwrap_or_else(|_| path.to_owned())
}

/// Snapshot once under the connection lock. A successful restore adds its alias
/// and path before the next registration is considered.
fn open_databases(conn: &Connection) -> anyhow::Result<Vec<(String, Option<String>)>> {
    let mut stmt = conn.prepare("SELECT database_name, path FROM duckdb_databases()")?;
    let rows = stmt.query_map([], |r| {
        let path: Option<String> = r.get(1)?;
        Ok((r.get(0)?, path.as_deref().map(canonical_database_path)))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn database_at<'a>(open: &'a [(String, Option<String>)], path: &str) -> Option<&'a str> {
    let target = canonical_database_path(path);
    open.iter()
        .find(|(_, path)| path.as_deref() == Some(&target))
        .map(|(alias, _)| alias.as_str())
}

fn database_named(open: &[(String, Option<String>)], alias: &str) -> bool {
    let alias = alias.to_lowercase();
    open.iter().any(|(name, _)| name.to_lowercase() == alias)
}

/// A registration whose path is relative was recorded against a working
/// directory the current process does not know; re-binding it to today's cwd
/// would silently attach a different file, so it is reported instead.
pub(crate) fn registered_path(path: &str) -> anyhow::Result<String> {
    let expanded = crate::storage::files::expand_tilde(path);
    anyhow::ensure!(
        std::path::Path::new(&expanded).is_absolute(),
        trf("error.relative_attachment", &[path])
    );
    Ok(expanded)
}

/// Copy the in-memory database into a new file at `staging`, refusing when
/// `target` is a database this connection has open: replacing it would pull
/// it out from under its own attachment.
pub(crate) fn copy_memory_to(staging: &str, target: &str) -> anyhow::Result<()> {
    crate::compute::db::with_connection(|conn| {
        if let Some(alias) = database_at(&open_databases(conn)?, target) {
            anyhow::bail!(trf("error.database_already_attached", &[alias]));
        }
        crate::compute::db::copy_memory_database_of(conn, staging)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_restore_checks_paths_and_aliases_from_the_same_batch() {
        let dir =
            std::env::temp_dir().join(format!("ducklocal_batch_restore_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("a.duckdb");
        let second = dir.join("b.duckdb");
        for path in [&first, &second] {
            drop(duckdb::Connection::open(path).unwrap());
        }
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let mut open = open_databases(&conn).unwrap();
        let mut restore = |path: &std::path::Path, alias: &str| {
            restore_database(
                &conn,
                &mut open,
                crate::storage::history::AttachedDatabase {
                    path: path.to_string_lossy().into_owned(),
                    alias: alias.into(),
                    read_only: true,
                },
            )
        };
        restore(&first, "Logs").unwrap();
        restore(&first, "Duplicate").unwrap();
        assert!(restore(&second, "LOGS").is_err());
        restore(&second, "Audit").unwrap();
        assert!(!database_named(&open, "Duplicate"));
        assert!(database_named(&open, "Audit"));
        drop(conn);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_history_write_rolls_back_live_database_attachment() {
        let _guard = crate::compute::db::connection_guard();
        crate::storage::history::with_test_history(|| {
            crate::compute::db::open_memory().unwrap();
            let path = std::env::temp_dir().join(format!(
                "ducklocal_attach_rollback_{}.duckdb",
                std::process::id()
            ));
            let path = path.to_string_lossy().into_owned();
            crate::storage::history::with_connection(|conn| {
                conn.execute_batch("DROP SEQUENCE attached_databases_id")?;
                Ok(())
            })
            .unwrap();
            assert!(attach_database(&path, false).is_err());
            assert!(crate::compute::db::with_connection(|conn| Ok(database_at(
                &open_databases(conn)?,
                &path
            )
            .is_none()))
            .unwrap());
            crate::compute::db::close().unwrap();
            std::fs::remove_file(path).ok();
        });
    }

    #[test]
    fn an_attached_database_comes_back_with_every_connection_until_detached() {
        let _guard = crate::compute::db::connection_guard();
        crate::storage::history::with_test_history(|| {
            let dir = std::env::temp_dir().join("ducklocal_state_attach_db");
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            let logs = dir.join("logs.duckdb").to_string_lossy().to_string();
            let base = dir.join("base.duckdb").to_string_lossy().to_string();

            crate::compute::db::open_memory().unwrap();
            // A path that does not exist yet becomes a new database.
            let alias = attach_database(&logs, false).unwrap();
            assert_eq!(alias, "logs");
            crate::compute::db::with_connection(|conn| {
                conn.execute_batch("CREATE TABLE logs.events AS SELECT 1 AS id")?;
                Ok(())
            })
            .unwrap();
            // Twice is refused, not attached under a second name.
            assert!(attach_database(&logs, false).is_err());

            // Another main database: the attachment follows it, read-only
            // or not as it was registered.
            crate::compute::db::open_file(&base).unwrap();
            assert!(reattach_registered_databases().is_empty());
            let catalog = crate::compute::catalog::load_catalog().unwrap();
            let names: Vec<&str> = catalog.iter().map(|d| d.name.as_str()).collect();
            assert_eq!(names, ["base", "logs"]);
            assert_eq!(catalog[1].tables[0].name, "events");
            assert!(!catalog[1].read_only);

            // Opening the attached file as the main database does not try to
            // attach it a second time.
            crate::compute::db::with_connection(|conn| {
                conn.query_row("SELECT count(*) FROM logs.events", [], |row| {
                    row.get::<_, i64>(0)
                })?;
                Ok(())
            })
            .unwrap();
            crate::compute::db::open_file(&logs).unwrap();
            assert!(reattach_registered_databases().is_empty());

            crate::compute::db::open_memory().unwrap();
            assert!(reattach_registered_databases().is_empty());
            detach_database("LOGS").unwrap();
            assert!(crate::storage::history::attached_databases()
                .unwrap()
                .is_empty());
            crate::compute::db::open_memory().unwrap();
            assert!(reattach_registered_databases().is_empty());
            assert_eq!(crate::compute::catalog::load_catalog().unwrap().len(), 1);
            std::fs::remove_dir_all(&dir).ok();
        });
    }
}
