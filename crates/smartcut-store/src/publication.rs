use super::{ArtifactMetadata, Store, StoreError};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub struct Publication {
    pub revision: u64,
    pub staged: [PathBuf; 2],
    pub outputs: [ArtifactMetadata; 2],
    pub status: String,
}

impl Store {
    pub(super) fn migrate_publications(&mut self) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version == 5 {
            tx.execute_batch("CREATE TABLE pending_exports(job_id TEXT PRIMARY KEY REFERENCES jobs(job_id), payload TEXT NOT NULL);")?;
            tx.execute(
                "INSERT INTO schema_migrations VALUES(6,?1)",
                [super::unix_time_seconds()],
            )?;
            tx.pragma_update(None, "user_version", 6)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn prepare_publication(&mut self, id: &str, entry: &Publication) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let actual: u64 =
            tx.query_row("SELECT revision FROM plans WHERE job_id=?1", [id], |r| {
                r.get(0)
            })?;
        if actual != entry.revision {
            return Err(StoreError::Conflict {
                expected: entry.revision,
                actual,
            });
        }
        tx.execute(
            "INSERT INTO pending_exports VALUES(?1,?2)",
            params![id, serde_json::to_string(entry)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn pending_publication(&self, id: &str) -> Result<Option<Publication>, StoreError> {
        let raw: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM pending_exports WHERE job_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn abandon_publication(&mut self, id: &str) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute("DELETE FROM pending_exports WHERE job_id=?1", [id])? == 1 {
            tx.execute("UPDATE jobs SET status='interrupted' WHERE job_id=?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }
}
