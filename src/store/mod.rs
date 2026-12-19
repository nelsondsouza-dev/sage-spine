use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::alert_machine::{IncidentState, OutboxState};
use crate::error::{Result, SpineError};

mod alerts;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertOutboxRow {
    pub id: String,
    pub channel_key: String,
    pub incident_id: String,
    pub summary: String,
    pub outbox_state: OutboxState,
    pub incident_state: IncidentState,
    pub sends: u32,
    pub max_sends: u32,
    pub owed: bool,
    pub ambiguous: u32,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub outbox_id: String,
    pub client_msg_id: String,
    pub remote_msg_id: String,
    pub recorded_at: i64,
}

#[derive(Clone)]
pub struct SpineStore {
    pub(crate) conn: Arc<Mutex<Connection>>,
}

const COLUMNS: &str = "id, channel_key, incident_id, summary, outbox_state, incident_state, \
    sends, max_sends, owed, ambiguous, created_at, updated_at";

const SCHEMA_SQL: &str = "\
CREATE TABLE IF NOT EXISTS alert_outbox(\
id TEXT PRIMARY KEY, \
channel_key TEXT NOT NULL, \
incident_id TEXT NOT NULL, \
summary TEXT NOT NULL, \
outbox_state TEXT NOT NULL CHECK (outbox_state IN ('none', 'pending', 'sent', 'arrived', 'stale', 'delivered', 'abandoned')), \
incident_state TEXT NOT NULL CHECK (incident_state IN ('open', 'closed')), \
sends INTEGER NOT NULL DEFAULT 0, \
max_sends INTEGER NOT NULL CHECK (max_sends >= 1), \
owed INTEGER NOT NULL CHECK (owed IN (0, 1)), \
ambiguous INTEGER NOT NULL DEFAULT 0, \
created_at INTEGER NOT NULL, \
updated_at INTEGER NOT NULL\
);\
CREATE UNIQUE INDEX IF NOT EXISTS idx_outbox_active_channel ON alert_outbox(channel_key) WHERE incident_state = 'open' OR outbox_state IN ('pending','sent','arrived','stale');\
CREATE INDEX IF NOT EXISTS idx_alert_outbox_pending ON alert_outbox(created_at ASC, id ASC) WHERE outbox_state = 'pending';\
CREATE TABLE IF NOT EXISTS delivery_receipts(\
outbox_id TEXT PRIMARY KEY REFERENCES alert_outbox(id) ON DELETE RESTRICT, \
client_msg_id TEXT NOT NULL UNIQUE, \
remote_msg_id TEXT NOT NULL, \
recorded_at INTEGER NOT NULL\
);";

fn row_to_alert(row: &Row<'_>) -> Result<AlertOutboxRow> {
    let outbox_state_str: String = row.get(4)?;
    let incident_state_str: String = row.get(5)?;
    let owed_raw: i64 = row.get(8)?;
    Ok(AlertOutboxRow {
        id: row.get(0)?,
        channel_key: row.get(1)?,
        incident_id: row.get(2)?,
        summary: row.get(3)?,
        outbox_state: OutboxState::parse(&outbox_state_str)?,
        incident_state: IncidentState::parse(&incident_state_str)?,
        sends: row.get::<_, i64>(6)?.max(0) as u32,
        max_sends: row.get::<_, i64>(7)?.max(0) as u32,
        owed: owed_raw != 0,
        ambiguous: row.get::<_, i64>(9)?.max(0) as u32,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn fetch_rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<AlertOutboxRow>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_alert(row)?);
    }
    Ok(out)
}

fn fetch_one_opt(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<AlertOutboxRow>> {
    let mut rows = fetch_rows(conn, sql, params)?;
    Ok(rows.pop())
}

fn is_unique_violation(err: &rusqlite::Error) -> bool {
    if err.sqlite_extended_error_code() == Some(rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE) {
        return true;
    }
    err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
        && err.to_string().contains("UNIQUE constraint failed")
}

impl SpineStore {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;\nPRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|e| SpineError::Validation(format!("store connection lock poisoned: {e}")))
    }

    fn fetch_by_id(conn: &Connection, outbox_id: &str) -> Result<Option<AlertOutboxRow>> {
        fetch_one_opt(
            conn,
            &format!("SELECT {COLUMNS} FROM alert_outbox WHERE id = ?1 LIMIT 1"),
            params![outbox_id],
        )
    }

    fn apply_guarded_update(
        &self,
        action: &str,
        outbox_id: &str,
        now: i64,
        update_sql: &str,
    ) -> Result<AlertOutboxRow> {
        if outbox_id.trim().is_empty() {
            return Err(SpineError::Validation("outbox_id must not be empty".into()));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(update_sql, params![now, outbox_id])?;
        if changed == 0 {
            return match Self::fetch_by_id(&tx, outbox_id)? {
                None => Err(SpineError::NotFound(format!(
                    "outbox row not found: {outbox_id}"
                ))),
                Some(row) => Err(SpineError::Conflict(format!(
                    "{action} rejected for outbox {outbox_id}: outbox_state={:?}, \
                     incident_state={:?}, sends={}, max_sends={}, owed={}",
                    row.outbox_state, row.incident_state, row.sends, row.max_sends, row.owed
                ))),
            };
        }
        let row = Self::fetch_by_id(&tx, outbox_id)?.ok_or_else(|| {
            SpineError::NotFound(format!("outbox row not found after update: {outbox_id}"))
        })?;
        tx.commit()?;
        Ok(row)
    }
}

#[cfg(test)]
#[path = "../store_tests.rs"]
mod tests;
