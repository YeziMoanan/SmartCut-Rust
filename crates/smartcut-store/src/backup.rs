use crate::{Connection, SCHEMA_VERSION, Store, StoreError};
use rusqlite::OpenFlags;
use std::{fs, path::Path};

impl Store {
    pub(crate) fn backup_before_upgrade(&self, path: &Path) -> Result<(), StoreError> {
        let version: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        if !(1..SCHEMA_VERSION).contains(&version) {
            return Ok(());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let backup = path.with_file_name(format!(
            "{name}.before-v{version}-{stamp}-{}.db",
            std::process::id()
        ));
        self.snapshot(&backup)
    }

    /// Consistent read transaction including committed pages in the WAL.
    pub fn snapshot(&self, destination: &Path) -> Result<(), StoreError> {
        snapshot(&self.connection, destination)
    }

    /// Read the backup without enabling WAL or migrating its schema. Upgrade only
    /// the new recovery database, which the user can open as a separate workspace.
    pub fn restore_snapshot(source: &Path, destination: &Path) -> Result<(), StoreError> {
        let connection = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        verify(&connection)?;
        snapshot(&connection, destination)?;
        Store::open(destination)?;
        Ok(())
    }
}

fn snapshot(connection: &Connection, destination: &Path) -> Result<(), StoreError> {
    let reserved = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    drop(reserved);
    let result = (|| -> Result<(), StoreError> {
        connection.execute("VACUUM INTO ?1", [destination.to_string_lossy()])?;
        let copy = Connection::open_with_flags(destination, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        verify(&copy)
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

fn verify(connection: &Connection) -> Result<(), StoreError> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(StoreError::UnsupportedSchema(version));
    }
    let integrity: String = connection.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
    if integrity != "ok" {
        return Err(StoreError::InvalidArtifact(format!(
            "数据库完整性检查失败：{integrity}"
        )));
    }
    // Also reject a different SQLite product which happens to have this schema version.
    for probe in [
        "SELECT job_id,source_path,status,revision FROM jobs LIMIT 0",
        "SELECT job_id,kind,path,verified FROM artifacts LIMIT 0",
        "SELECT key,value FROM settings LIMIT 0",
    ] {
        connection.prepare(probe)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn snapshot_includes_wal_commits_and_restores_into_a_separate_database() {
        let dir = std::env::temp_dir().join(format!(
            "smartcut-backup-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let saved = dir.join("backup.db");
        let recovered = dir.join("recovery.db");
        let mut live = Store::open(dir.join("state.db")).unwrap();
        live.set_setting("label", "before").unwrap();
        live.snapshot(&saved).unwrap();
        live.set_setting("label", "after").unwrap();
        assert!(live.snapshot(&saved).is_err());
        Store::restore_snapshot(&saved, &recovered).unwrap();
        assert_eq!(
            Store::open(&recovered)
                .unwrap()
                .get_setting("label")
                .unwrap()
                .as_deref(),
            Some("before")
        );
        assert_eq!(live.get_setting("label").unwrap().as_deref(), Some("after"));
        assert!(Store::restore_snapshot(&saved, &recovered).is_err());
        drop(live);
        fs::remove_dir_all(dir).unwrap();
    }
}
