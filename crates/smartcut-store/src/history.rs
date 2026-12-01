use super::{Store, StoreError};

impl Store {
    /// Read one page of revision IDs using the history table's composite key.
    /// The list never materializes plan payloads or source transcripts.
    pub fn revision_ids(&self, id: &str, before: Option<i64>) -> Result<Vec<u64>, StoreError> {
        let mut query = self.connection.prepare(
            "SELECT revision FROM plan_history WHERE id=?1 AND revision < ?2 ORDER BY revision DESC LIMIT 50"
        )?;
        let rows = query.query_map((id, before.unwrap_or(i64::MAX)), |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}
