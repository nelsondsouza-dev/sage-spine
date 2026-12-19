use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::error::{Result, SpineError};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS usage_calls (
    id TEXT PRIMARY KEY,
    trace_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    model TEXT NOT NULL,
    provider TEXT NOT NULL,
    input_tokens INTEGER NOT NULL CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL CHECK (output_tokens >= 0),
    cost_usd REAL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS usage_tool_results (
    id TEXT PRIMARY KEY,
    call_id TEXT NOT NULL REFERENCES usage_calls(id) ON DELETE CASCADE,
    trace_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_usage_calls_created
    ON usage_calls(created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_usage_calls_agent_created
    ON usage_calls(agent_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_usage_tool_results_agent
    ON usage_tool_results(agent_id);
"#;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCall {
    pub id: String,
    pub trace_id: String,
    pub agent_id: String,
    pub model: String,
    pub provider: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: Option<f64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageToolResult {
    pub id: String,
    pub call_id: String,
    pub trace_id: String,
    pub agent_id: String,
    pub tool_name: String,
    pub ok: bool,
    pub duration_ms: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRollup {
    pub total_calls: u64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub known_cost_usd: f64,
    pub unknown_cost_calls: u64,
    pub total_tool_results: u64,
    pub failed_tool_results: u64,
}

pub fn validate_cost_usd(cost: f64) -> Result<f64> {
    if !cost.is_finite() || cost < 0.0 {
        return Err(SpineError::Validation(format!(
            "usage call cost_usd must be finite and non-negative, got {cost}"
        )));
    }
    Ok(cost)
}

#[derive(Clone)]
pub struct UsageLedger {
    pub(crate) conn: Arc<Mutex<Connection>>,
}

impl UsageLedger {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init_conn(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init_conn(conn)
    }

    fn init_conn(conn: Connection) -> Result<Self> {
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| SpineError::Validation("usage ledger mutex poisoned".to_owned()))?;
        f(&conn)
    }

    pub fn record_call(&self, call: &UsageCall) -> Result<()> {
        if let Some(cost) = call.cost_usd {
            validate_cost_usd(cost)?;
        }
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_calls (
                    id, trace_id, agent_id, model, provider,
                    input_tokens, output_tokens, cost_usd, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    call.id,
                    call.trace_id,
                    call.agent_id,
                    call.model,
                    call.provider,
                    call.input_tokens,
                    call.output_tokens,
                    call.cost_usd,
                    call.created_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn record_tool_result(&self, tool: &UsageToolResult) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_tool_results (
                    id, call_id, trace_id, agent_id, tool_name, ok, duration_ms, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    tool.id,
                    tool.call_id,
                    tool.trace_id,
                    tool.agent_id,
                    tool.tool_name,
                    tool.ok,
                    tool.duration_ms,
                    tool.created_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_calls(&self, agent_id: Option<&str>, limit: usize) -> Result<Vec<UsageCall>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.with_conn(|conn| {
            let mut stmt = match agent_id {
                Some(_) => conn.prepare_cached(
                    "SELECT
                        id, trace_id, agent_id, model, provider,
                        input_tokens, output_tokens, cost_usd, created_at
                     FROM usage_calls
                     WHERE agent_id = ?1
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?2",
                )?,
                None => conn.prepare_cached(
                    "SELECT
                        id, trace_id, agent_id, model, provider,
                        input_tokens, output_tokens, cost_usd, created_at
                     FROM usage_calls
                     ORDER BY created_at DESC, id DESC
                     LIMIT ?1",
                )?,
            };
            let map_row = |row: &rusqlite::Row<'_>| {
                Ok(UsageCall {
                    id: row.get(0)?,
                    trace_id: row.get(1)?,
                    agent_id: row.get(2)?,
                    model: row.get(3)?,
                    provider: row.get(4)?,
                    input_tokens: row.get(5)?,
                    output_tokens: row.get(6)?,
                    cost_usd: row.get(7)?,
                    created_at: row.get(8)?,
                })
            };
            let rows = match agent_id {
                Some(agent) => stmt.query_map(params![agent, limit], map_row)?,
                None => stmt.query_map(params![limit], map_row)?,
            };
            let mut calls = Vec::new();
            for row in rows {
                calls.push(row?);
            }
            Ok(calls)
        })
    }

    pub fn rollup(&self, agent_id: Option<&str>) -> Result<UsageRollup> {
        self.with_conn(|conn| {
            let (
                total_calls,
                total_input_tokens,
                total_output_tokens,
                known_cost_usd,
                unknown_cost_calls,
            ) = query_call_rollup(conn, agent_id)?;

            let (total_tool_results, failed_tool_results) = query_tool_rollup(conn, agent_id)?;

            Ok(UsageRollup {
                total_calls: to_u64(total_calls, "total_calls")?,
                total_input_tokens,
                total_output_tokens,
                known_cost_usd,
                unknown_cost_calls: to_u64(unknown_cost_calls, "unknown_cost_calls")?,
                total_tool_results: to_u64(total_tool_results, "total_tool_results")?,
                failed_tool_results: to_u64(failed_tool_results, "failed_tool_results")?,
            })
        })
    }
}

fn query_call_rollup(
    conn: &Connection,
    agent_id: Option<&str>,
) -> std::result::Result<(i64, i64, i64, f64, i64), rusqlite::Error> {
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, f64>(3)?,
            row.get::<_, i64>(4)?,
        ))
    };
    match agent_id {
        Some(agent) => {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END), 0)
                 FROM usage_calls
                 WHERE agent_id = ?1",
            )?;
            stmt.query_row(params![agent], map_row)
        }
        None => {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(cost_usd), 0.0),
                    COALESCE(SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END), 0)
                 FROM usage_calls",
            )?;
            stmt.query_row([], map_row)
        }
    }
}

fn query_tool_rollup(
    conn: &Connection,
    agent_id: Option<&str>,
) -> std::result::Result<(i64, i64), rusqlite::Error> {
    let map_row = |row: &rusqlite::Row<'_>| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?));
    match agent_id {
        Some(agent) => {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), 0)
                 FROM usage_tool_results
                 WHERE agent_id = ?1",
            )?;
            stmt.query_row(params![agent], map_row)
        }
        None => {
            let mut stmt = conn.prepare_cached(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END), 0)
                 FROM usage_tool_results",
            )?;
            stmt.query_row([], map_row)
        }
    }
}

fn to_u64(value: i64, field: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| {
        SpineError::Validation(format!("usage rollup field {field} was negative: {value}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_call(
        id: &str,
        agent_id: &str,
        input_tokens: i64,
        output_tokens: i64,
        cost_usd: Option<f64>,
        created_at: i64,
    ) -> UsageCall {
        UsageCall {
            id: id.to_owned(),
            trace_id: format!("trace-{id}"),
            agent_id: agent_id.to_owned(),
            model: "test-model".to_owned(),
            provider: "test-provider".to_owned(),
            input_tokens,
            output_tokens,
            cost_usd,
            created_at,
        }
    }

    fn sample_tool(id: &str, call_id: &str, agent_id: &str, ok: bool) -> UsageToolResult {
        UsageToolResult {
            id: id.to_owned(),
            call_id: call_id.to_owned(),
            trace_id: format!("trace-{call_id}"),
            agent_id: agent_id.to_owned(),
            tool_name: "test-tool".to_owned(),
            ok,
            duration_ms: 12,
            created_at: 2_000,
        }
    }

    fn query_call_cost_is_null(ledger: &UsageLedger, id: &str) -> Result<bool> {
        let conn = ledger
            .conn
            .lock()
            .map_err(|_| SpineError::Validation("usage ledger mutex poisoned".to_owned()))?;
        let is_null = conn.query_row(
            "SELECT cost_usd IS NULL FROM usage_calls WHERE id = ?1",
            params![id],
            |row| row.get::<_, bool>(0),
        )?;
        Ok(is_null)
    }

    fn query_call_cost(ledger: &UsageLedger, id: &str) -> Result<Option<f64>> {
        let conn = ledger
            .conn
            .lock()
            .map_err(|_| SpineError::Validation("usage ledger mutex poisoned".to_owned()))?;
        let cost = conn.query_row(
            "SELECT cost_usd FROM usage_calls WHERE id = ?1",
            params![id],
            |row| row.get::<_, Option<f64>>(0),
        )?;
        Ok(cost)
    }

    #[test]
    fn unknown_cost_is_stored_as_sql_null_not_zero() -> Result<()> {
        let ledger = UsageLedger::open_in_memory()?;
        ledger.record_call(&sample_call(
            "known-zero",
            "agent-a",
            20,
            4,
            Some(0.0),
            1_001,
        ))?;

        assert!(!query_call_cost_is_null(&ledger, "known-zero")?);
        assert_eq!(query_call_cost(&ledger, "known-zero")?, Some(0.0));

        let known_only = ledger.rollup(Some("agent-a"))?;
        assert_eq!(known_only.unknown_cost_calls, 0);
        assert!(known_only.known_cost_usd.abs() < f64::EPSILON);

        ledger.record_call(&sample_call("unknown", "agent-a", 10, 2, None, 1_000))?;

        assert!(query_call_cost_is_null(&ledger, "unknown")?);

        let rollup = ledger.rollup(Some("agent-a"))?;
        assert_eq!(rollup.unknown_cost_calls, 1);
        assert!(rollup.known_cost_usd.abs() < f64::EPSILON);
        Ok(())
    }

    #[test]
    fn rollup_mixes_known_and_unknown_costs_per_agent_and_globally() -> Result<()> {
        let ledger = UsageLedger::open_in_memory()?;
        ledger.record_call(&sample_call("a1", "agent-a", 10, 5, Some(0.25), 1_000))?;
        ledger.record_call(&sample_call("a2", "agent-a", 20, 6, None, 1_001))?;
        ledger.record_call(&sample_call("b1", "agent-b", 1, 2, Some(0.5), 1_002))?;
        ledger.record_call(&sample_call("b2", "agent-b", 3, 4, None, 1_003))?;

        let agent_a = ledger.rollup(Some("agent-a"))?;
        assert_eq!(agent_a.total_calls, 2);
        assert_eq!(agent_a.total_input_tokens, 30);
        assert_eq!(agent_a.total_output_tokens, 11);
        assert!((agent_a.known_cost_usd - 0.25).abs() < 1e-9);
        assert_eq!(agent_a.unknown_cost_calls, 1);

        let global = ledger.rollup(None)?;
        assert_eq!(global.total_calls, 4);
        assert_eq!(global.total_input_tokens, 34);
        assert_eq!(global.total_output_tokens, 17);
        assert!((global.known_cost_usd - 0.75).abs() < 1e-9);
        assert_eq!(global.unknown_cost_calls, 2);
        Ok(())
    }

    #[test]
    fn tool_results_require_existing_call_and_rollup_cleanly() -> Result<()> {
        let ledger = UsageLedger::open_in_memory()?;
        ledger.record_call(&sample_call("call-a1", "agent-a", 1, 2, None, 1_000))?;
        ledger.record_call(&sample_call("call-b1", "agent-b", 3, 4, Some(1.0), 1_001))?;

        ledger.record_tool_result(&sample_tool("t1", "call-a1", "agent-a", true))?;
        ledger.record_tool_result(&sample_tool("t2", "call-a1", "agent-a", false))?;
        ledger.record_tool_result(&sample_tool("t3", "call-b1", "agent-b", true))?;

        let agent_a = ledger.rollup(Some("agent-a"))?;
        assert_eq!(agent_a.total_tool_results, 2);
        assert_eq!(agent_a.failed_tool_results, 1);

        let global = ledger.rollup(None)?;
        assert_eq!(global.total_tool_results, 3);
        assert_eq!(global.failed_tool_results, 1);

        let missing_call =
            ledger.record_tool_result(&sample_tool("t4", "does-not-exist", "agent-a", true));
        assert!(missing_call.is_err());
        assert_eq!(ledger.rollup(None)?.total_tool_results, 3);
        Ok(())
    }

    #[test]
    fn list_calls_filters_orders_and_limits() -> Result<()> {
        let ledger = UsageLedger::open_in_memory()?;
        ledger.record_call(&sample_call("a-old", "agent-a", 1, 1, None, 100))?;
        ledger.record_call(&sample_call("a-new", "agent-a", 2, 2, Some(0.1), 300))?;
        ledger.record_call(&sample_call("a-mid", "agent-a", 3, 3, None, 200))?;
        ledger.record_call(&sample_call("b-new", "agent-b", 4, 4, None, 400))?;

        let calls = ledger.list_calls(Some("agent-a"), 10)?;
        let ids: Vec<&str> = calls.iter().map(|call| call.id.as_str()).collect();
        assert_eq!(ids, vec!["a-new", "a-mid", "a-old"]);

        let limited = ledger.list_calls(Some("agent-a"), 2)?;
        let limited_ids: Vec<&str> = limited.iter().map(|call| call.id.as_str()).collect();
        assert_eq!(limited_ids, vec!["a-new", "a-mid"]);

        let all = ledger.list_calls(None, 10)?;
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].id, "b-new");
        Ok(())
    }

    #[test]
    fn record_call_rejects_non_finite_and_negative_cost_without_inserting() -> Result<()> {
        let ledger = UsageLedger::open_in_memory()?;
        ledger.record_call(&sample_call("baseline", "agent-a", 5, 2, Some(0.1), 100))?;

        for (idx, bad_cost) in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -0.01]
            .into_iter()
            .enumerate()
        {
            let err = ledger
                .record_call(&sample_call(
                    &format!("bad-{idx}"),
                    "agent-a",
                    10,
                    5,
                    Some(bad_cost),
                    200,
                ))
                .expect_err("non-finite or negative cost must fail");
            assert!(
                matches!(err, SpineError::Validation(_)),
                "expected validation error for {bad_cost}, got {err:?}"
            );
        }

        let calls = ledger.list_calls(None, 10)?;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "baseline");
        let rollup = ledger.rollup(None)?;
        assert_eq!(rollup.total_calls, 1);
        assert!((rollup.known_cost_usd - 0.1).abs() < 1e-9);
        assert_eq!(rollup.unknown_cost_calls, 0);
        Ok(())
    }
}
