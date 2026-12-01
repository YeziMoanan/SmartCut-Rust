use super::{Store, StoreError};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use smartcut_core::EditPlan;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueRow {
    pub id: String,
    pub source: String,
    pub output: String,
    pub status: String,
    pub detail: String,
}

impl Store {
    pub fn enqueue(&mut self, plan: &EditPlan, fingerprint: &str) -> Result<(), StoreError> {
        plan.validate()?;
        self.connection.execute(
            "INSERT INTO export_queue(id,position,source,output,payload,fingerprint)
             SELECT ?1,COALESCE(MAX(position),0)+1,?2,?3,?4,?5 FROM export_queue",
            params![
                plan.job_id,
                plan.source_path,
                plan.output_path,
                serde_json::to_string(plan)?,
                fingerprint
            ],
        )?;
        Ok(())
    }

    pub fn queue_rows(&self) -> Result<Vec<QueueRow>, StoreError> {
        let mut stmt = self
            .connection
            .prepare("SELECT id,source,output,status,detail FROM export_queue ORDER BY position")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(QueueRow {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    output: r.get(2)?,
                    status: r.get(3)?,
                    detail: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?)
    }

    pub fn adjust_queue(&mut self, id: &str, action: &str) -> Result<(), StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = match action {
            "cancel" => tx.execute("UPDATE export_queue SET status=CASE WHEN status='queued' THEN 'cancelled' ELSE 'cancelling' END WHERE id=?1 AND status IN ('running','queued')",[id])?,
            "retry" => tx.execute("UPDATE export_queue SET status='queued',detail='' WHERE id=?1 AND status IN ('failed','interrupted','cancelled') AND NOT EXISTS(SELECT 1 FROM pending_exports WHERE job_id=?1)",[id])?,
            "up" | "down" => {
                let pos:i64=tx.query_row("SELECT position FROM export_queue WHERE id=?1 AND status='queued'",[id],|r|r.get(0)).optional()?.ok_or_else(||StoreError::InvalidStatus("只能移动等待中的任务".into()))?;
                let query=if action=="up" {"SELECT MAX(position) FROM export_queue WHERE status='queued' AND position<?1"} else {"SELECT MIN(position) FROM export_queue WHERE status='queued' AND position>?1"};
                if let Some(other)=tx.query_row(query,[pos],|r|r.get::<_,Option<i64>>(0))? {
                    tx.execute("UPDATE export_queue SET position=CASE WHEN position=?1 THEN ?2 ELSE ?1 END WHERE position IN (?1,?2)",params![pos,other])?;
                }
                1
            }
            _=>0,
        };
        if changed == 0 {
            return Err(StoreError::InvalidStatus(
                "操作不适用于任务的当前状态".into(),
            ));
        }
        tx.commit()?;
        Ok(())
    }

    // Called only while holding the queue runner's exclusive OS file lock.
    pub fn recover_queue(&self) -> Result<(), StoreError> {
        self.connection.execute("UPDATE export_queue SET status=COALESCE(
          (SELECT status FROM jobs WHERE job_id=export_queue.id AND status IN ('completed','completed_with_warnings','failed','cancelled')), 'interrupted'),
          detail='上次运行中断，请核对输出后重试。' WHERE status IN ('running','cancelling')",[])?;
        Ok(())
    }

    pub fn claim_next(&mut self) -> Result<Option<(EditPlan, String)>, StoreError> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let next:Option<(String,String,String)>=tx.query_row("SELECT id,payload,fingerprint FROM export_queue WHERE status='queued' ORDER BY position LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        let Some((id, payload, fingerprint)) = next else {
            return Ok(None);
        };
        let plan = serde_json::from_str(&payload)?;
        tx.execute(
            "UPDATE export_queue SET status='running',detail='' WHERE id=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(Some((plan, fingerprint)))
    }

    pub fn queue_cancel_requested(&self, id: &str) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT status='cancelling' FROM export_queue WHERE id=?1",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn finish_queued(&self, id: &str, failure: Option<&str>) -> Result<(), StoreError> {
        if let Some(detail) = failure {
            self.connection.execute("UPDATE export_queue SET status=CASE WHEN status='cancelling' THEN 'cancelled' ELSE 'failed' END,detail=?2 WHERE id=?1",params![id,detail])?;
        } else {
            let n=self.connection.execute("UPDATE export_queue SET status=(SELECT status FROM jobs WHERE job_id=?1),detail='' WHERE id=?1 AND EXISTS(SELECT 1 FROM jobs WHERE job_id=?1 AND status IN ('completed','completed_with_warnings'))",[id])?;
            if n != 1 {
                return Err(StoreError::InvalidStatus("导出没有登记完成状态".into()));
            }
        }
        Ok(())
    }
}
