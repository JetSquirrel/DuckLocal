//! DuckDB extension listing and `INSTALL`/`LOAD`/`UPDATE` actions (blocking; call via `smol::unblock`).

use anyhow::{anyhow, Result};
use duckdb::Connection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Builtin,
    Repository,
    Other,
    NotInstalled,
}

#[derive(Clone, Debug)]
pub struct ExtensionInfo {
    pub name: String,
    pub loaded: bool,
    pub installed: bool,
    pub origin: Origin,
    pub version: Option<String>,
    pub installed_from: Option<String>,
    pub description: Option<String>,
}

impl ExtensionInfo {
    pub fn can_install(&self) -> bool {
        !self.installed
    }

    pub fn can_load(&self) -> bool {
        self.installed && !self.loaded
    }

    pub fn can_update(&self) -> bool {
        self.installed && self.origin == Origin::Repository
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionAction {
    Install,
    Load,
    Update,
}

pub fn list_of(conn: &Connection) -> Result<Vec<ExtensionInfo>> {
    let mut stmt = conn.prepare(
        "SELECT extension_name, loaded, installed, install_mode, extension_version, \
                installed_from, description \
         FROM duckdb_extensions() \
         ORDER BY loaded DESC, installed DESC, extension_name",
    )?;
    let rows = stmt.query_map([], |row| {
        let non_empty = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
        let mode: Option<String> = row.get(3)?;
        let installed: bool = row.get::<_, Option<bool>>(2)?.unwrap_or(false);
        let origin = match mode.as_deref() {
            Some("STATICALLY_LINKED") => Origin::Builtin,
            Some("REPOSITORY") => Origin::Repository,
            _ if installed => Origin::Other,
            _ => Origin::NotInstalled,
        };
        Ok(ExtensionInfo {
            name: row.get(0)?,
            loaded: row.get::<_, Option<bool>>(1)?.unwrap_or(false),
            installed,
            origin,
            version: non_empty(row.get(4)?),
            installed_from: non_empty(row.get(5)?),
            description: non_empty(row.get(6)?),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Validate `name` against `duckdb_extensions()` before interpolating it as an identifier.
pub fn apply_of(conn: &Connection, name: &str, action: ExtensionAction) -> Result<()> {
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let known = valid
        && conn.query_row(
            "SELECT count(*) > 0 FROM duckdb_extensions() WHERE extension_name = ?1",
            [name],
            |r| r.get::<_, bool>(0),
        )?;
    if !known {
        return Err(anyhow!("Unknown extension: {name}"));
    }
    match action {
        ExtensionAction::Install => conn.execute_batch(&format!("INSTALL {name}"))?,
        ExtensionAction::Load => conn.execute_batch(&format!("LOAD {name}"))?,
        ExtensionAction::Update => {
            let mut stmt = conn.prepare(&format!("UPDATE EXTENSIONS ({name})"))?;
            let mut rows = stmt.query([])?;
            while rows.next()?.is_some() {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    #[test]
    fn bundled_extensions_are_builtin_and_loaded() {
        let list = list_of(&mem()).unwrap();
        // The build bundles parquet and json (Cargo.toml features).
        for name in ["parquet", "json"] {
            let ext = list.iter().find(|e| e.name == name).unwrap();
            assert_eq!(ext.origin, Origin::Builtin, "{name}");
            assert!(ext.loaded && ext.installed, "{name}");
            assert!(!ext.can_install() && !ext.can_load() && !ext.can_update());
        }
        // Loaded ones sort first.
        let first_unloaded = list.iter().position(|e| !e.loaded).unwrap_or(list.len());
        assert!(list[first_unloaded..].iter().all(|e| !e.loaded));
    }

    #[test]
    fn loading_a_builtin_is_harmless_and_unknown_names_are_refused() {
        let conn = mem();
        apply_of(&conn, "parquet", ExtensionAction::Load).unwrap();
        for name in ["no_such_extension", "parquet; DROP TABLE x", ""] {
            assert!(
                apply_of(&conn, name, ExtensionAction::Install).is_err(),
                "{name}"
            );
        }
    }
}
