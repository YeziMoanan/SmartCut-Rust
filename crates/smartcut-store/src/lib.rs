//! SQLite persistence for plans, job summaries, artifacts, transcripts, and local settings.

mod backup;
mod delivered_plan;
pub mod publication;
pub mod queue;
mod settings_cas;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use smartcut_core::EditPlan;
use thiserror::Error;

const SCHEMA_VERSION: i64 = 6;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("plan serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid plan: {0}")]
    InvalidPlan(#[from] smartcut_core::PlanError),
    #[error("unsupported database schema version {0}")]
    UnsupportedSchema(i64),
    #[error("job ID {0} does not exist")]
    UnknownJob(String),
    #[error("剪辑计划版本冲突：期望 {expected}，当前 {actual}")]
    Conflict { expected: u64, actual: u64 },
    #[error("invalid job status {0}")]
    InvalidStatus(String),
    #[error("invalid artifact metadata: {0}")]
    InvalidArtifact(String),
    #[error("invalid transcription evidence: {0}")]
    InvalidTranscription(String),
    #[error("failed to create database directory: {0}")]
    CreateDirectory(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSummary {
    pub job_id: String,
    pub source_path: String,
    pub status: String,
    pub revision: u64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactRecord {
    pub id: i64,
    pub job_id: String,
    pub kind: String,
    pub path: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
    pub verified: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactMetadata {
    pub kind: String,
    pub path: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
    pub verified: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TranscriptStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(StoreError::InvalidTranscription(format!(
                "unknown status {other}"
            ))),
        }
    }
}

/// Metadata for a cached transcript. The transcript JSON itself stays on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptRecord {
    pub cache_key: String,
    pub job_id: Option<String>,
    pub source_path: String,
    pub model_fingerprint: String,
    pub model_path: String,
    pub stream_index: u32,
    pub result_path: Option<String>,
    pub status: TranscriptStatus,
    pub error_message: Option<String>,
    /// Unix time in milliseconds.
    /// The value supplied to `upsert_transcript` is ignored and replaced by the store.
    pub updated_at: i64,
}

mod history;

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if path != Path::new(":memory:")
            && let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version == SCHEMA_VERSION {
            return Ok(Self { connection });
        }
        // A new desktop session may start several CLI processes concurrently.
        // Serialize the upgrade and its backup across those processes.
        let _migration_guard = if path != Path::new(":memory:") {
            let mut lock_path = path.as_os_str().to_owned();
            lock_path.push(".migration.lock");
            let guard = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lock_path)?;
            guard.lock()?;
            connection.pragma_update(None, "journal_mode", "WAL")?;
            Some(guard)
        } else {
            None
        };
        let mut store = Self { connection };
        if path != Path::new(":memory:") {
            store.backup_before_upgrade(path)?;
        }
        store.migrate()?;
        Ok(store)
    }

    /// Save a draft and its current plan payload in one SQLite transaction.
    pub fn save_draft(&mut self, plan: &EditPlan) -> Result<(), StoreError> {
        self.save_revision(plan, None).map(|_| ())
    }

    pub fn save_revision(
        &mut self,
        candidate: &EditPlan,
        expected: Option<u64>,
    ) -> Result<EditPlan, StoreError> {
        candidate.validate()?;
        let now = unix_time_seconds();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let previous: Option<String> = transaction
            .query_row(
                "SELECT payload_json FROM plans WHERE job_id=?1",
                [&candidate.job_id],
                |r| r.get(0),
            )
            .optional()?;
        let prior: Option<EditPlan> = previous.as_deref().map(serde_json::from_str).transpose()?;
        let actual = prior.as_ref().map_or(0, |p| p.revision);
        if let Some(expected) = expected
            && expected != actual
        {
            return Err(StoreError::Conflict { expected, actual });
        }
        let mut plan = candidate.clone();
        plan.revision = actual;
        if prior.as_ref() == Some(&plan) {
            return Ok(plan);
        }
        if transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_exports WHERE job_id=?1)",
            [&plan.job_id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(StoreError::InvalidStatus(
                "请先从最近任务核对中断的产物，或放弃该次补登后再修改草稿".into(),
            ));
        }
        plan.revision = actual + 1;
        let payload = serde_json::to_string(&plan)?;
        transaction.execute(
            "INSERT INTO jobs (job_id, source_path, status, revision, created_at, updated_at)
             VALUES (?1, ?2, 'draft', ?3, ?4, ?4)
             ON CONFLICT(job_id) DO UPDATE SET
               source_path = excluded.source_path,
               status = 'draft',
               revision = excluded.revision,
               updated_at = excluded.updated_at",
            params![plan.job_id, plan.source_path, plan.revision, now],
        )?;
        transaction.execute(
            "INSERT INTO plans (job_id, schema_version, revision, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(job_id) DO UPDATE SET
               schema_version = excluded.schema_version,
               revision = excluded.revision,
               payload_json = excluded.payload_json,
               updated_at = excluded.updated_at",
            params![
                plan.job_id,
                plan.schema_version,
                plan.revision,
                payload,
                now
            ],
        )?;
        transaction.commit()?;
        Ok(plan)
    }

    pub fn plan_revision(&self, id: &str, revision: u64) -> Result<Option<EditPlan>, StoreError> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM plan_history WHERE id=?1 AND revision=?2",
                params![id, revision],
                |r| r.get(0),
            )
            .optional()?;
        Ok(payload.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn events_after(&self, id: &str, seq: u64) -> Result<Vec<(u64, String, u64)>, StoreError> {
        let mut q=self.connection.prepare("SELECT seq,status,revision FROM job_events WHERE id=?1 AND seq>?2 ORDER BY seq LIMIT 500")?;
        Ok(
            q.query_map(params![id, seq], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<Vec<_>, _>>()?,
        )
    }

    pub fn list_jobs(&self) -> Result<Vec<JobSummary>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT job_id, source_path, status, revision, updated_at
             FROM jobs ORDER BY updated_at DESC, job_id ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(JobSummary {
                job_id: row.get(0)?,
                source_path: row.get(1)?,
                status: row.get(2)?,
                revision: row.get::<_, i64>(3)?.max(0) as u64,
                updated_at: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    pub fn load_plan(&self, job_id: &str) -> Result<Option<EditPlan>, StoreError> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload_json FROM plans WHERE job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|payload| serde_json::from_str(&payload).map_err(StoreError::from))
            .transpose()
    }

    /// Insert or update transcript metadata by the globally stable cache key.
    /// Transcript JSON remains in the cache directory; only its relative path is stored here.
    pub fn upsert_transcript(
        &mut self,
        record: &TranscriptRecord,
    ) -> Result<TranscriptRecord, StoreError> {
        validate_transcript_record(record)?;

        let transaction = self.connection.transaction()?;
        if let Some(job_id) = record.job_id.as_deref() {
            let exists = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE job_id = ?1)",
                [job_id],
                |row| row.get::<_, bool>(0),
            )?;
            if !exists {
                return Err(StoreError::UnknownJob(job_id.to_owned()));
            }
        }

        let previous_timestamp: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(updated_at), 0) FROM transcripts",
            [],
            |row| row.get(0),
        )?;
        let updated_at = unix_time_millis().max(previous_timestamp.saturating_add(1));
        transaction.execute(
            "INSERT INTO transcripts
                (cache_key, job_id, source_path, model_fingerprint, model_path, stream_index,
                 result_path, status, error_message, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(cache_key) DO UPDATE SET
                job_id = excluded.job_id,
                source_path = excluded.source_path,
                model_fingerprint = excluded.model_fingerprint,
                model_path = excluded.model_path,
                stream_index = excluded.stream_index,
                result_path = excluded.result_path,
                status = excluded.status,
                error_message = excluded.error_message,
                updated_at = excluded.updated_at",
            params![
                record.cache_key,
                record.job_id,
                record.source_path,
                record.model_fingerprint,
                record.model_path,
                record.stream_index,
                record.result_path,
                record.status.as_str(),
                record.error_message,
                updated_at,
            ],
        )?;
        transaction.commit()?;

        self.get_transcript(&record.cache_key)?.ok_or_else(|| {
            StoreError::InvalidTranscription("upserted row could not be read".into())
        })
    }

    /// Find transcript metadata for its globally stable analysis cache key.
    pub fn get_transcript(&self, cache_key: &str) -> Result<Option<TranscriptRecord>, StoreError> {
        self.connection
            .query_row(
                "SELECT cache_key, job_id, source_path, model_fingerprint, model_path, stream_index,
                        result_path, status, error_message, updated_at
                 FROM transcripts WHERE cache_key = ?1",
                [cache_key],
                transcript_from_row,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// List transcript cache entries associated with a job, newest first.
    pub fn list_transcripts(&self, job_id: &str) -> Result<Vec<TranscriptRecord>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT cache_key, job_id, source_path, model_fingerprint, model_path, stream_index,
                    result_path, status, error_message, updated_at
             FROM transcripts WHERE job_id = ?1
             ORDER BY updated_at DESC, cache_key ASC",
        )?;
        let rows = statement.query_map([job_id], transcript_from_row)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Return the most recently updated transcript entry associated with a job.
    pub fn latest_transcript(&self, job_id: &str) -> Result<Option<TranscriptRecord>, StoreError> {
        self.connection
            .query_row(
                "SELECT cache_key, job_id, source_path, model_fingerprint, model_path, stream_index,
                        result_path, status, error_message, updated_at
                 FROM transcripts WHERE job_id = ?1
                 ORDER BY updated_at DESC, cache_key ASC LIMIT 1",
                [job_id],
                transcript_from_row,
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Record an output after the caller has independently verified it.
    pub fn record_artifact(
        &mut self,
        job_id: &str,
        kind: &str,
        path: &str,
        size_bytes: u64,
        sha256: Option<&str>,
        verified: bool,
    ) -> Result<ArtifactRecord, StoreError> {
        let now = unix_time_seconds();
        let transaction = self.connection.transaction()?;
        let exists = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE job_id = ?1)",
            [job_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !exists {
            return Err(StoreError::UnknownJob(job_id.to_owned()));
        }
        transaction.execute(
            "INSERT INTO artifacts (job_id, kind, path, size_bytes, sha256, verified, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![job_id, kind, path, size_bytes, sha256, verified, now],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(ArtifactRecord {
            id,
            job_id: job_id.to_owned(),
            kind: kind.to_owned(),
            path: path.to_owned(),
            size_bytes,
            sha256: sha256.map(str::to_owned),
            verified,
            created_at: now,
        })
    }

    /// Atomically save the final plan, register its video and subtitle files,
    /// and set the job's delivered status. The job is created if it does not
    /// exist yet. Artifact kinds must be exactly `video` and `subtitle`.
    pub fn complete_export(
        &mut self,
        plan: &EditPlan,
        artifacts: [ArtifactMetadata; 2],
        status: &str,
    ) -> Result<Vec<ArtifactRecord>, StoreError> {
        plan.validate()?;
        if !matches!(status, "completed" | "completed_with_warnings") {
            return Err(StoreError::InvalidStatus(status.to_owned()));
        }
        validate_export_artifacts(&artifacts, status)?;

        let payload = serde_json::to_string(plan)?;
        let now = unix_time_seconds();
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<(u64, String)> = transaction
            .query_row(
                "SELECT revision,payload_json FROM plans WHERE job_id=?1",
                [&plan.job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((actual, saved)) = current
            && (actual != plan.revision || serde_json::from_str::<EditPlan>(&saved)? != *plan)
        {
            return Err(StoreError::Conflict {
                expected: plan.revision,
                actual,
            });
        }
        transaction.execute(
            "INSERT INTO jobs (job_id, source_path, status, revision, created_at, updated_at)
             VALUES (?1, ?2, 'draft', ?3, ?4, ?4)
             ON CONFLICT(job_id) DO UPDATE SET
               source_path = excluded.source_path,
               revision = excluded.revision,
               updated_at = excluded.updated_at",
            params![plan.job_id, plan.source_path, plan.revision, now],
        )?;
        transaction.execute(
            "INSERT INTO plans (job_id, schema_version, revision, payload_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(job_id) DO UPDATE SET
               schema_version = excluded.schema_version,
               revision = excluded.revision,
               payload_json = excluded.payload_json,
               updated_at = excluded.updated_at",
            params![
                plan.job_id,
                plan.schema_version,
                plan.revision,
                payload,
                now
            ],
        )?;

        let mut records = Vec::with_capacity(2);
        for artifact in &artifacts {
            records.push(insert_artifact(&transaction, &plan.job_id, artifact, now)?);
        }
        transaction.execute(
            "UPDATE jobs SET status = ?2, updated_at = ?3 WHERE job_id = ?1",
            params![plan.job_id, status, now],
        )?;
        if transaction.execute(
            "DELETE FROM pending_exports WHERE job_id=?1",
            [&plan.job_id],
        )? > 0
        {
            transaction.execute(
                "UPDATE export_queue SET status=?2,detail='' WHERE id=?1",
                params![plan.job_id, status],
            )?;
        }
        transaction.commit()?;
        Ok(records)
    }

    pub fn list_artifacts(&self, job_id: &str) -> Result<Vec<ArtifactRecord>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT id, job_id, kind, path, size_bytes, sha256, verified, created_at
             FROM artifacts WHERE job_id = ?1 ORDER BY id ASC",
        )?;
        let rows = statement.query_map([job_id], |row| {
            Ok(ArtifactRecord {
                id: row.get(0)?,
                job_id: row.get(1)?,
                kind: row.get(2)?,
                path: row.get(3)?,
                size_bytes: row.get::<_, i64>(4)?.max(0) as u64,
                sha256: row.get(5)?,
                verified: row.get(6)?,
                created_at: row.get(7)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    pub fn set_job_status(
        &mut self,
        job_id: &str,
        revision: u64,
        status: &str,
    ) -> Result<(), StoreError> {
        const ALLOWED: &[&str] = &[
            "draft",
            "queued",
            "running",
            "completed",
            "completed_with_warnings",
            "failed",
            "cancelled",
            "interrupted",
        ];
        if !ALLOWED.contains(&status) {
            return Err(StoreError::InvalidStatus(status.to_owned()));
        }
        let changed = self.connection.execute(
            "UPDATE jobs SET status = ?2, updated_at = ?3 WHERE job_id = ?1 AND revision=?4",
            params![job_id, status, unix_time_seconds(), revision],
        )?;
        if changed == 0 {
            if let Some(plan) = self.load_plan(job_id)? {
                return Err(StoreError::Conflict {
                    expected: revision,
                    actual: plan.revision,
                });
            }
            return Err(StoreError::UnknownJob(job_id.to_owned()));
        }
        Ok(())
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<(), StoreError> {
        self.connection.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, unix_time_seconds()],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.connection
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(StoreError::from)
    }

    fn migrate(&mut self) -> Result<(), StoreError> {
        let mut current: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current > SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchema(current));
        }
        if current == 0 {
            let transaction = self.connection.transaction()?;
            transaction.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at INTEGER NOT NULL
                 );
                 CREATE TABLE jobs (
                    job_id TEXT PRIMARY KEY NOT NULL,
                    source_path TEXT NOT NULL,
                    status TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0),
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE plans (
                    job_id TEXT PRIMARY KEY NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                    schema_version INTEGER NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0),
                    payload_json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE artifacts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                    kind TEXT NOT NULL,
                    path TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
                    sha256 TEXT,
                    verified INTEGER NOT NULL CHECK (verified IN (0, 1)),
                    created_at INTEGER NOT NULL
                 );
                 CREATE INDEX artifacts_job_idx ON artifacts(job_id, id);
                 CREATE TABLE settings (
                    key TEXT PRIMARY KEY NOT NULL,
                    value TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                 );",
            )?;
            transaction.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![1, unix_time_seconds()],
            )?;
            transaction.pragma_update(None, "user_version", 1)?;
            transaction.commit()?;
            current = 1;
        }
        if current == 1 {
            let transaction = self.connection.transaction()?;
            transaction.execute_batch(
                "CREATE TABLE transcripts (
                    cache_key TEXT PRIMARY KEY NOT NULL
                        CHECK (length(cache_key) = 64 AND cache_key NOT GLOB '*[^0-9a-f]*'),
                    job_id TEXT REFERENCES jobs(job_id) ON DELETE SET NULL,
                    source_path TEXT NOT NULL,
                    model_fingerprint TEXT NOT NULL
                        CHECK (length(model_fingerprint) = 64 AND model_fingerprint NOT GLOB '*[^0-9a-f]*'),
                    model_path TEXT NOT NULL,
                    stream_index INTEGER NOT NULL CHECK (stream_index BETWEEN 0 AND 4294967295),
                    result_path TEXT,
                    status TEXT NOT NULL CHECK (status IN ('pending', 'running', 'completed', 'failed', 'cancelled')),
                    error_message TEXT,
                    updated_at INTEGER NOT NULL,
                    CHECK (
                        (status = 'completed' AND result_path IS NOT NULL AND error_message IS NULL)
                        OR (status != 'completed' AND result_path IS NULL)
                    )
                 );
                 CREATE INDEX transcripts_job_idx ON transcripts(job_id, updated_at DESC, cache_key ASC);",
            )?;
            transaction.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![2, unix_time_seconds()],
            )?;
            transaction.pragma_update(None, "user_version", 2)?;
            transaction.commit()?;
            current = 2;
        }
        if current == 2 {
            let transaction = self.connection.transaction()?;
            transaction.execute_batch(
                "CREATE TABLE export_queue(
                id TEXT PRIMARY KEY, position INTEGER NOT NULL, source TEXT NOT NULL,
                output TEXT NOT NULL, payload TEXT NOT NULL, fingerprint TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'queued', detail TEXT NOT NULL DEFAULT '');
                CREATE INDEX export_queue_status ON export_queue(status,position);",
            )?;
            transaction.execute(
                "INSERT INTO schema_migrations VALUES(3,?1)",
                [unix_time_seconds()],
            )?;
            transaction.pragma_update(None, "user_version", 3)?;
            transaction.commit()?;
            current = 3;
        }
        if current == 3 {
            let tx = self.connection.transaction()?;
            tx.execute_batch("CREATE TABLE plan_history(id TEXT NOT NULL,revision INTEGER NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(id,revision));
                INSERT INTO plan_history SELECT job_id,revision,payload_json FROM plans;
                CREATE TRIGGER log_plan_insert AFTER INSERT ON plans BEGIN INSERT INTO plan_history SELECT NEW.job_id,NEW.revision,NEW.payload_json WHERE NOT EXISTS(SELECT 1 FROM plan_history WHERE id=NEW.job_id AND revision=NEW.revision); END;
                CREATE TRIGGER log_plan_update AFTER UPDATE ON plans BEGIN INSERT INTO plan_history SELECT NEW.job_id,NEW.revision,NEW.payload_json WHERE NOT EXISTS(SELECT 1 FROM plan_history WHERE id=NEW.job_id AND revision=NEW.revision); END;
                CREATE TABLE job_events(id TEXT NOT NULL,seq INTEGER NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL,PRIMARY KEY(id,seq));
                INSERT INTO job_events SELECT job_id,1,status,revision FROM jobs;
                CREATE TRIGGER job_created AFTER INSERT ON jobs BEGIN INSERT INTO job_events VALUES(NEW.job_id,1,NEW.status,NEW.revision); END;
                CREATE TRIGGER job_changed AFTER UPDATE ON jobs WHEN NEW.status!=OLD.status OR NEW.revision!=OLD.revision BEGIN
                INSERT INTO job_events SELECT NEW.job_id,COALESCE(MAX(seq),0)+1,NEW.status,NEW.revision FROM job_events WHERE id=NEW.job_id; END;")?;
            tx.execute(
                "INSERT INTO schema_migrations VALUES(4,?1)",
                [unix_time_seconds()],
            )?;
            tx.pragma_update(None, "user_version", 4)?;
            tx.commit()?;
        }
        if current < 5 {
            self.migrate_delivered_plan()?;
        }
        if current < 6 {
            self.migrate_publications()?;
        }
        Ok(())
    }
}

fn validate_transcript_record(record: &TranscriptRecord) -> Result<(), StoreError> {
    validate_sha256("cache key", &record.cache_key)?;
    validate_sha256("model fingerprint", &record.model_fingerprint)?;
    if let Some(job_id) = record.job_id.as_deref() {
        validate_text("job ID", job_id, 512)?;
    }
    validate_text("source path", &record.source_path, 32_768)?;
    validate_text("model path", &record.model_path, 32_768)?;
    if !Path::new(&record.source_path).is_absolute() {
        return Err(StoreError::InvalidTranscription(
            "source path must be absolute".to_owned(),
        ));
    }
    if !Path::new(&record.model_path).is_absolute() {
        return Err(StoreError::InvalidTranscription(
            "model path must be absolute".to_owned(),
        ));
    }

    if let Some(path) = record.result_path.as_deref() {
        validate_relative_json_path(path)?;
    }
    match record.status {
        TranscriptStatus::Completed if record.result_path.is_none() => {
            return Err(StoreError::InvalidTranscription(
                "completed transcript requires a result JSON path".to_owned(),
            ));
        }
        TranscriptStatus::Completed if record.error_message.is_some() => {
            return Err(StoreError::InvalidTranscription(
                "completed transcript cannot contain an error message".to_owned(),
            ));
        }
        status if status != TranscriptStatus::Completed && record.result_path.is_some() => {
            return Err(StoreError::InvalidTranscription(
                "only completed transcripts can reference a result JSON path".to_owned(),
            ));
        }
        _ => {}
    }
    if let Some(error) = record.error_message.as_deref() {
        validate_text("error message", error, 4_096)?;
    }
    Ok(())
}

fn validate_sha256(label: &str, value: &str) -> Result<(), StoreError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(StoreError::InvalidTranscription(format!(
            "{label} must be a 64-character lowercase SHA-256 hex digest"
        )));
    }
    Ok(())
}

fn validate_text(label: &str, value: &str, max_bytes: usize) -> Result<(), StoreError> {
    if value.trim().is_empty() {
        return Err(StoreError::InvalidTranscription(format!(
            "{label} must not be empty"
        )));
    }
    if value.len() > max_bytes || value.contains('\0') {
        return Err(StoreError::InvalidTranscription(format!(
            "{label} exceeds the supported size or contains a null byte"
        )));
    }
    Ok(())
}

fn validate_relative_json_path(value: &str) -> Result<(), StoreError> {
    if value.is_empty()
        || value.len() > 4_096
        || value.contains('\0')
        || value.contains('\\')
        || value.contains(':')
        || !value.to_ascii_lowercase().ends_with(".json")
        || value
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(StoreError::InvalidTranscription(
            "result path must be a safe relative path to a JSON file using '/' separators"
                .to_owned(),
        ));
    }
    Ok(())
}

fn transcript_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TranscriptRecord> {
    let stream_index = row.get::<_, i64>(5)?;
    let status_text = row.get::<_, String>(7)?;
    let status = TranscriptStatus::parse(&status_text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error.to_string(),
            )),
        )
    })?;
    Ok(TranscriptRecord {
        cache_key: row.get(0)?,
        job_id: row.get(1)?,
        source_path: row.get(2)?,
        model_fingerprint: row.get(3)?,
        model_path: row.get(4)?,
        stream_index: u32::try_from(stream_index).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Integer,
                Box::new(error),
            )
        })?,
        result_path: row.get(6)?,
        status,
        error_message: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

fn validate_export_artifacts(
    artifacts: &[ArtifactMetadata; 2],
    status: &str,
) -> Result<(), StoreError> {
    let has_video = artifacts.iter().filter(|item| item.kind == "video").count() == 1;
    let has_subtitle = artifacts
        .iter()
        .filter(|item| item.kind == "subtitle")
        .count()
        == 1;
    if !has_video || !has_subtitle {
        return Err(StoreError::InvalidArtifact(
            "completion requires one video and one subtitle artifact".to_owned(),
        ));
    }
    if status == "completed" && artifacts.iter().any(|item| !item.verified) {
        return Err(StoreError::InvalidArtifact(
            "completed status requires both artifacts to be verified".to_owned(),
        ));
    }
    for artifact in artifacts {
        if artifact.path.trim().is_empty() {
            return Err(StoreError::InvalidArtifact(format!(
                "{} artifact path must not be empty",
                artifact.kind
            )));
        }
        if artifact.size_bytes > i64::MAX as u64 {
            return Err(StoreError::InvalidArtifact(format!(
                "{} artifact size exceeds SQLite's integer range",
                artifact.kind
            )));
        }
    }
    Ok(())
}

fn insert_artifact(
    transaction: &rusqlite::Transaction<'_>,
    job_id: &str,
    artifact: &ArtifactMetadata,
    now: i64,
) -> Result<ArtifactRecord, rusqlite::Error> {
    transaction.execute(
        "INSERT INTO artifacts (job_id, kind, path, size_bytes, sha256, verified, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            job_id,
            artifact.kind,
            artifact.path,
            artifact.size_bytes,
            artifact.sha256,
            artifact.verified,
            now
        ],
    )?;
    Ok(ArtifactRecord {
        id: transaction.last_insert_rowid(),
        job_id: job_id.to_owned(),
        kind: artifact.kind.clone(),
        path: artifact.path.clone(),
        size_bytes: artifact.size_bytes,
        sha256: artifact.sha256.clone(),
        verified: artifact.verified,
        created_at: now,
    })
}

fn unix_time_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn unix_time_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartcut_core::{SubtitleCue, TimeBase, TimeRange};

    fn plan(job_id: &str) -> EditPlan {
        EditPlan {
            schema_version: 1,
            job_id: job_id.into(),
            source_path: "素材/input.mp4".into(),
            time_base: TimeBase::MILLISECONDS,
            source_duration_ticks: 5_000,
            cut_review: None,
            revision: 2,
            locked: vec![],
            keep: vec![TimeRange::new(0, 5_000)],
            output_audio_stream_indices: None,
            analysis_audio_stream_index: None,
            continuous_audio: None,
            subtitles: vec![SubtitleCue::new(100, 900, "测试")],
            output_path: Some("output.mp4".into()),
            srt_path: Some("output.srt".into()),
        }
    }

    fn export_artifacts(video_verified: bool, subtitle_verified: bool) -> [ArtifactMetadata; 2] {
        [
            ArtifactMetadata {
                kind: "video".into(),
                path: "deliveries/剪辑.mp4".into(),
                size_bytes: 12_345,
                sha256: Some("video-hash".into()),
                verified: video_verified,
            },
            ArtifactMetadata {
                kind: "subtitle".into(),
                path: "deliveries/剪辑.srt".into(),
                size_bytes: 321,
                sha256: Some("subtitle-hash".into()),
                verified: subtitle_verified,
            },
        ]
    }

    fn transcript(status: TranscriptStatus) -> TranscriptRecord {
        TranscriptRecord {
            cache_key: "a".repeat(64),
            job_id: Some("job-asr".into()),
            source_path: "C:\\素材\\input.mp4".into(),
            model_fingerprint: "b".repeat(64),
            model_path: "C:\\models\\whisper-large".into(),
            stream_index: 4,
            result_path: (status == TranscriptStatus::Completed)
                .then(|| "transcripts/aaaaaaaa.json".into()),
            status,
            error_message: None,
            updated_at: 0,
        }
    }

    #[test]
    fn saves_and_restores_a_plan_and_jobs() {
        let mut store = Store::open(":memory:").unwrap();
        let saved = store.save_revision(&plan("job-a"), Some(0)).unwrap();
        assert_eq!(store.load_plan("job-a").unwrap(), Some(saved));
        let jobs = store.list_jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, "draft");
        assert_eq!(jobs[0].revision, 1);
    }

    #[test]
    fn stale_writer_cannot_replace_a_revision_or_publish_an_old_render() {
        let mut db = Store::open(":memory:").unwrap();
        let first = db.save_revision(&plan("shared"), Some(0)).unwrap();
        assert_eq!(db.save_revision(&first, Some(1)).unwrap(), first);
        let mut changed = first.clone();
        changed.keep = vec![TimeRange::new(0, 2_000)];
        let second = db.save_revision(&changed, Some(1)).unwrap();
        assert_eq!(second.revision, 2);
        assert!(matches!(
            db.save_revision(&first, Some(1)),
            Err(StoreError::Conflict { actual: 2, .. })
        ));
        assert!(matches!(
            db.complete_export(&first, export_artifacts(true, true), "completed"),
            Err(StoreError::Conflict { .. })
        ));
        assert!(matches!(
            db.set_job_status("shared", 1, "failed"),
            Err(StoreError::Conflict { .. })
        ));
        assert_eq!(db.plan_revision("shared", 1).unwrap(), Some(first));
        assert_eq!(
            db.events_after("shared", 1).unwrap(),
            vec![(2, "draft".into(), 2)]
        );
        assert_eq!(db.load_plan("shared").unwrap(), Some(second));
        assert!(db.list_artifacts("shared").unwrap().is_empty());
    }

    #[test]
    fn transcript_metadata_upserts_and_can_be_looked_up_and_listed() {
        let mut store = Store::open(":memory:").unwrap();
        store.save_draft(&plan("job-asr")).unwrap();

        let pending = store
            .upsert_transcript(&transcript(TranscriptStatus::Pending))
            .unwrap();
        assert_eq!(pending.status, TranscriptStatus::Pending);
        assert!(pending.result_path.is_none());
        assert!(pending.updated_at > 0);

        let completed = TranscriptRecord {
            status: TranscriptStatus::Completed,
            ..transcript(TranscriptStatus::Completed)
        };
        let completed = store.upsert_transcript(&completed).unwrap();
        assert_eq!(completed.status, TranscriptStatus::Completed);
        assert_eq!(completed.stream_index, 4);
        assert_eq!(
            completed.result_path.as_deref(),
            Some("transcripts/aaaaaaaa.json")
        );
        assert!(completed.updated_at > pending.updated_at);
        assert_eq!(
            store.get_transcript(&completed.cache_key).unwrap(),
            Some(completed.clone())
        );
        assert_eq!(
            store.list_transcripts("job-asr").unwrap(),
            vec![completed.clone()]
        );
        assert_eq!(store.latest_transcript("job-asr").unwrap(), Some(completed));
        assert!(store.get_transcript(&"f".repeat(64)).unwrap().is_none());

        let unassociated = TranscriptRecord {
            cache_key: "d".repeat(64),
            job_id: None,
            ..transcript(TranscriptStatus::Running)
        };
        assert_eq!(store.upsert_transcript(&unassociated).unwrap().job_id, None);
    }

    #[test]
    fn transcript_errors_are_optional_and_invalid_paths_and_jobs_are_rejected() {
        let mut store = Store::open(":memory:").unwrap();
        store.save_draft(&plan("job-asr")).unwrap();

        let cancelled = TranscriptRecord {
            status: TranscriptStatus::Cancelled,
            error_message: Some("用户取消".into()),
            ..transcript(TranscriptStatus::Cancelled)
        };
        assert_eq!(
            store
                .upsert_transcript(&cancelled)
                .unwrap()
                .error_message
                .as_deref(),
            Some("用户取消")
        );

        let failed_without_detail = TranscriptRecord {
            cache_key: "c".repeat(64),
            status: TranscriptStatus::Failed,
            ..transcript(TranscriptStatus::Failed)
        };
        assert_eq!(
            store
                .upsert_transcript(&failed_without_detail)
                .unwrap()
                .error_message,
            None
        );

        let mut invalid_path = transcript(TranscriptStatus::Completed);
        invalid_path.result_path = Some("../outside/result.json".into());
        assert!(matches!(
            store.upsert_transcript(&invalid_path),
            Err(StoreError::InvalidTranscription(_))
        ));

        let mut unknown_job = transcript(TranscriptStatus::Pending);
        unknown_job.job_id = Some("missing-job".into());
        assert!(matches!(
            store.upsert_transcript(&unknown_job),
            Err(StoreError::UnknownJob(_))
        ));

        let mut absolute_result = transcript(TranscriptStatus::Completed);
        absolute_result.result_path = Some("C:/cache/transcript.json".into());
        assert!(matches!(
            store.upsert_transcript(&absolute_result),
            Err(StoreError::InvalidTranscription(_))
        ));
    }

    #[test]
    fn migrates_existing_v1_database_without_losing_jobs() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);
                 CREATE TABLE jobs (
                    job_id TEXT PRIMARY KEY NOT NULL,
                    source_path TEXT NOT NULL,
                    status TEXT NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0),
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE plans (
                    job_id TEXT PRIMARY KEY NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                    schema_version INTEGER NOT NULL,
                    revision INTEGER NOT NULL CHECK (revision >= 0),
                    payload_json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE artifacts (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
                    kind TEXT NOT NULL,
                    path TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
                    sha256 TEXT,
                    verified INTEGER NOT NULL CHECK (verified IN (0, 1)),
                    created_at INTEGER NOT NULL
                 );
                 CREATE TABLE settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO schema_migrations (version, applied_at) VALUES (1, 1);
                 INSERT INTO jobs (job_id, source_path, status, revision, created_at, updated_at)
                    VALUES ('job-existing', 'C:/media/input.mp4', 'draft', 3, 1, 2);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        let mut store = Store { connection };
        store.migrate().unwrap();

        let version: i64 = store
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(store.list_jobs().unwrap()[0].job_id, "job-existing");
        assert_eq!(store.list_transcripts("job-existing").unwrap(), Vec::new());
        let migration_count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(migration_count, SCHEMA_VERSION);
    }

    #[test]
    fn stores_settings_and_verified_artifacts() {
        let mut store = Store::open(":memory:").unwrap();
        store.save_draft(&plan("job-b")).unwrap();
        store
            .set_setting("ffmpeg_path", "C:\\media tools\\ffmpeg.exe")
            .unwrap();
        assert_eq!(
            store.get_setting("ffmpeg_path").unwrap().as_deref(),
            Some("C:\\media tools\\ffmpeg.exe")
        );
        let artifact = store
            .record_artifact("job-b", "video", "output.mp4", 42, Some("abc"), true)
            .unwrap();
        assert!(artifact.verified);
        assert_eq!(store.list_artifacts("job-b").unwrap(), vec![artifact]);
    }

    #[test]
    fn complete_export_creates_unknown_job_and_commits_plan_artifacts_and_status() {
        let mut store = Store::open(":memory:").unwrap();
        let final_plan = plan("job-new");
        let records = store
            .complete_export(&final_plan, export_artifacts(true, true), "completed")
            .unwrap();

        assert_eq!(store.load_plan("job-new").unwrap(), Some(final_plan));
        let jobs = store.list_jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, "completed");
        assert_eq!(jobs[0].revision, 2);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].kind, "video");
        assert_eq!(records[1].kind, "subtitle");
        assert!(records.iter().all(|record| record.verified));
        assert_eq!(store.list_artifacts("job-new").unwrap(), records);
    }

    #[test]
    fn complete_export_rolls_back_plan_job_and_first_artifact_if_second_fails() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_subtitle_artifact
                 BEFORE INSERT ON artifacts WHEN NEW.kind = 'subtitle'
                 BEGIN SELECT RAISE(ABORT, 'subtitle write rejected'); END;",
            )
            .unwrap();

        let result = store.complete_export(
            &plan("job-atomic"),
            export_artifacts(true, true),
            "completed",
        );
        assert!(matches!(result, Err(StoreError::Sql(_))));
        assert!(store.load_plan("job-atomic").unwrap().is_none());
        assert!(store.list_jobs().unwrap().is_empty());
        assert!(store.list_artifacts("job-atomic").unwrap().is_empty());
    }

    #[test]
    fn warnings_status_can_record_unverified_output_but_completed_cannot() {
        let mut store = Store::open(":memory:").unwrap();
        let rejected = store.complete_export(
            &plan("job-unverified"),
            export_artifacts(true, false),
            "completed",
        );
        assert!(matches!(rejected, Err(StoreError::InvalidArtifact(_))));
        assert!(store.list_jobs().unwrap().is_empty());

        let records = store
            .complete_export(
                &plan("job-warning"),
                export_artifacts(true, false),
                "completed_with_warnings",
            )
            .unwrap();
        assert_eq!(records.len(), 2);
        assert!(records[0].verified);
        assert!(!records[1].verified);
        assert_eq!(
            store.list_jobs().unwrap()[0].status,
            "completed_with_warnings"
        );
        assert_eq!(store.list_artifacts("job-warning").unwrap(), records);
    }
}
