use super::{Store, StoreError, unix_time_seconds};
use rusqlite::params;

impl Store {
    /// Replace a settings document only if its stored snapshot still matches.
    pub fn compare_setting(
        &mut self,
        key: &str,
        expected: Option<&str>,
        new_value: &str,
    ) -> Result<bool, StoreError> {
        let updated = match expected {
            Some(previous) => self.connection.execute(
                "UPDATE settings SET value=?3, updated_at=?4 WHERE key=?1 AND value=?2",
                params![key, previous, new_value, unix_time_seconds()],
            )?,
            None => self.connection.execute(
                "INSERT INTO settings(key,value,updated_at) VALUES (?1,?2,?3) ON CONFLICT(key) DO NOTHING",
                params![key, new_value, unix_time_seconds()],
            )?,
        };
        Ok(updated == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::Store;

    #[test]
    fn stale_settings_snapshot_cannot_overwrite_another_review() {
        let mut store = Store::open(":memory:").unwrap();
        assert!(store.compare_setting("labels", None, "first").unwrap());
        assert!(
            !store
                .compare_setting("labels", None, "stale insert")
                .unwrap()
        );
        assert!(
            store
                .compare_setting("labels", Some("first"), "second")
                .unwrap()
        );
        assert!(
            !store
                .compare_setting("labels", Some("first"), "stale update")
                .unwrap()
        );
        assert_eq!(
            store.get_setting("labels").unwrap().as_deref(),
            Some("second")
        );
    }
}
