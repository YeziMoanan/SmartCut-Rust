use crate::{Store, StoreError};
use rusqlite::OptionalExtension;
use smartcut_core::EditPlan;

impl Store {
    pub(crate) fn migrate_delivered_plan(&mut self) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != 4 {
            return Ok(());
        }
        tx.execute_batch("CREATE TABLE artifact_plan(
            artifact_id INTEGER PRIMARY KEY REFERENCES artifacts(id) ON DELETE CASCADE,
            job_id TEXT NOT NULL, revision INTEGER NOT NULL,
            FOREIGN KEY(job_id,revision) REFERENCES plan_history(id,revision));
            CREATE TRIGGER snapshot_video_plan AFTER INSERT ON artifacts WHEN NEW.kind='video' AND NEW.verified=1 BEGIN
            INSERT INTO artifact_plan(artifact_id,job_id,revision) SELECT NEW.id,job_id,revision FROM plans WHERE job_id=NEW.job_id;
            END;")?;
        tx.execute(
            "INSERT INTO schema_migrations VALUES(5,?1)",
            [crate::unix_time_seconds()],
        )?;
        tx.pragma_update(None, "user_version", 5)?;
        tx.commit()?;
        Ok(())
    }

    pub fn artifact_plan(&self, artifact_id: i64) -> Result<Option<EditPlan>, StoreError> {
        let payload: Option<String> = self.connection.query_row(
            "SELECT h.payload FROM artifact_plan p JOIN plan_history h ON h.id=p.job_id AND h.revision=p.revision WHERE p.artifact_id=?1",
            [artifact_id], |r| r.get(0)).optional()?;
        Ok(payload.map(|v| serde_json::from_str(&v)).transpose()?)
    }
}
