use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::{extract::State, http::StatusCode, response::IntoResponse, Json, Router};
use tokio::task::JoinHandle;

use super::*;
use crate::alert_machine::{IncidentState, OutboxState};
use crate::ledger::{UsageCall, UsageLedger, UsageToolResult};

struct ServerState {
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    fail_channels: std::sync::Mutex<std::collections::HashSet<String>>,
    sabotage_store: Option<SpineStore>,
    delay_ms: u64,
}

struct MockEndpoint {
    addr: SocketAddr,
    state: Arc<ServerState>,
    handle: JoinHandle<()>,
}

impl MockEndpoint {
    async fn start(
        fail_channels: &[&str],
        delay_ms: u64,
        sabotage_store: Option<SpineStore>,
    ) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| SpineError::Delivery(format!("bind mock server: {e}")))?;
        let addr = listener
            .local_addr()
            .map_err(|e| SpineError::Delivery(format!("mock local_addr: {e}")))?;
        let state = Arc::new(ServerState {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            fail_channels: std::sync::Mutex::new(
                fail_channels.iter().map(|s| (*s).to_owned()).collect(),
            ),
            sabotage_store,
            delay_ms,
        });
        let app = Router::new()
            .fallback(handle_send)
            .with_state(Arc::clone(&state));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            addr,
            state,
            handle,
        })
    }

    fn client(&self) -> HttpAlertClient {
        HttpAlertClient::new(DeliveryTarget {
            endpoint_url: format!("http://{}/sendMessage", self.addr),
            bot_token: Some("test-token".to_owned()),
            chat_id: "chat-perf".to_owned(),
        })
    }
}

impl Drop for MockEndpoint {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_send(
    State(state): State<Arc<ServerState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let active = state.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    state.max_in_flight.fetch_max(active, Ordering::SeqCst);
    if state.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(state.delay_ms)).await;
    }
    let channel = body["channel_key"].as_str().unwrap_or("");
    let outbox_id = body["outbox_id"].as_str().unwrap_or("");
    if let Some(store) = &state.sabotage_store {
        let _ = store.mark_arrived(outbox_id, 999);
    }
    let should_fail = state
        .fail_channels
        .lock()
        .map(|set| set.contains(channel))
        .unwrap_or(false);
    state.in_flight.fetch_sub(1, Ordering::SeqCst);
    if should_fail {
        (StatusCode::INTERNAL_SERVER_ERROR, "simulated failure").into_response()
    } else {
        (StatusCode::OK, Json(serde_json::json!({"message_id": 77}))).into_response()
    }
}

fn call(id: &str, agent: &str, input: i64, output: i64, cost: Option<f64>, ts: i64) -> UsageCall {
    UsageCall {
        id: id.to_owned(),
        trace_id: format!("tr-{id}"),
        agent_id: agent.to_owned(),
        model: "m".to_owned(),
        provider: "p".to_owned(),
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
        created_at: ts,
    }
}

fn tool(id: &str, call_id: &str, agent: &str, ok: bool) -> UsageToolResult {
    UsageToolResult {
        id: id.to_owned(),
        call_id: call_id.to_owned(),
        trace_id: format!("tr-{call_id}"),
        agent_id: agent.to_owned(),
        tool_name: "read".to_owned(),
        ok,
        duration_ms: 5,
        created_at: 10,
    }
}

#[test]
fn perf_schema_creates_indexes_on_ledger_and_outbox() -> Result<()> {
    let ledger = UsageLedger::open_in_memory()?;
    {
        let conn = ledger
            .conn
            .lock()
            .map_err(|_| SpineError::Validation("ledger lock poisoned".into()))?;
        for idx in [
            "idx_usage_calls_created",
            "idx_usage_calls_agent_created",
            "idx_usage_tool_results_agent",
        ] {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index' AND name = ?1",
                rusqlite::params![idx],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1, "missing ledger index {idx}");
        }
    }

    let store = SpineStore::open_in_memory()?;
    let conn = store
        .conn
        .lock()
        .map_err(|_| SpineError::Validation("store lock poisoned".into()))?;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index' AND name = 'idx_alert_outbox_pending'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn perf_ledger_split_queries_cover_some_none_and_empty() -> Result<()> {
    let ledger = UsageLedger::open_in_memory()?;
    assert!(ledger.list_calls(Some("missing"), 10)?.is_empty());
    assert!(ledger.list_calls(None, 10)?.is_empty());
    assert_eq!(ledger.rollup(Some("missing"))?.total_calls, 0);
    assert_eq!(ledger.rollup(None)?.total_tool_results, 0);

    ledger.record_call(&call("c1", "a1", 10, 5, Some(0.2), 100))?;
    ledger.record_call(&call("c2", "a1", 20, 6, None, 200))?;
    ledger.record_call(&call("c3", "a2", 30, 7, Some(0.3), 300))?;
    ledger.record_tool_result(&tool("t1", "c1", "a1", true))?;
    ledger.record_tool_result(&tool("t2", "c2", "a1", false))?;
    ledger.record_tool_result(&tool("t3", "c3", "a2", true))?;

    assert_eq!(ledger.list_calls(Some("a1"), 1)?.len(), 1);
    assert_eq!(ledger.list_calls(None, 2)?.len(), 2);
    assert!(ledger.list_calls(Some("a1' OR '1'='1"), 10)?.is_empty());
    assert_eq!(ledger.rollup(Some("a1' OR '1'='1"))?.total_calls, 0);

    let r_a1 = ledger.rollup(Some("a1"))?;
    assert_eq!(r_a1.total_calls, 2);
    assert_eq!(r_a1.failed_tool_results, 1);
    let r_all = ledger.rollup(None)?;
    assert_eq!(r_all.total_calls, 3);
    assert_eq!(r_all.total_tool_results, 3);
    Ok(())
}

#[test]
fn perf_record_arrived_receipt_atomic_success_errors_and_rollback() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    assert!(matches!(
        store.record_arrived_receipt(" ", "c", "r", 1),
        Err(SpineError::Validation(_))
    ));
    assert!(matches!(
        store.record_arrived_receipt("id", " ", "r", 1),
        Err(SpineError::Validation(_))
    ));
    assert!(matches!(
        store.record_arrived_receipt("id", "c", " ", 1),
        Err(SpineError::Validation(_))
    ));
    assert!(matches!(
        store.record_arrived_receipt("missing", "c", "r", 1),
        Err(SpineError::NotFound(_))
    ));

    let row1 = store.open_degraded_incident("chan-1", "down", 3, 10)?;
    assert!(matches!(
        store.record_arrived_receipt(&row1.id, "cid-1", "rm-1", 11),
        Err(SpineError::Conflict(_))
    ));
    let sent1 = store.begin_send(&row1.id, 12)?;
    let receipt = store.record_arrived_receipt(&sent1.id, "cid-dup", "rm-1", 13)?;
    assert_eq!(receipt.remote_msg_id, "rm-1");

    let row2 = store.open_degraded_incident("chan-2", "down", 3, 14)?;
    let sent2 = store.begin_send(&row2.id, 15)?;
    assert!(matches!(
        store.record_arrived_receipt(&sent2.id, "cid-dup", "rm-2", 16),
        Err(SpineError::Conflict(_))
    ));
    let after_rollback = store
        .list_all()?
        .into_iter()
        .find(|r| r.id == sent2.id)
        .ok_or_else(|| SpineError::NotFound("row2 missing".into()))?;
    assert_eq!(after_rollback.outbox_state, OutboxState::Sent);
    assert!(after_rollback.owed);
    assert_eq!(after_rollback.incident_state, IncidentState::Open);
    Ok(())
}

#[tokio::test]
async fn perf_flush_pending_bounded_concurrency_and_retry() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let endpoint = MockEndpoint::start(&["chan-2", "chan-7"], 30, None).await?;
    let client = endpoint.client();
    assert_eq!(flush_pending(&store, &client, 100).await?, 0);

    let exhausted = store.open_degraded_incident("chan-exhaust", "bad", 1, 101)?;
    store.begin_send(&exhausted.id, 102)?;
    store.mark_send_failed(&exhausted.id, 103)?;
    assert_eq!(flush_pending(&store, &client, 104).await?, 0);
    let abandoned = store
        .list_all()?
        .into_iter()
        .find(|r| r.id == exhausted.id)
        .ok_or_else(|| SpineError::NotFound("exhausted row missing".into()))?;
    assert_eq!(abandoned.outbox_state, OutboxState::Abandoned);
    assert!(!abandoned.owed);

    for idx in 0..12 {
        store.open_degraded_incident(&format!("chan-{idx}"), "degraded", 2, 200 + idx)?;
    }
    let first = flush_pending(&store, &client, 300).await?;
    assert_eq!(first, 10);
    let peak = endpoint.state.max_in_flight.load(Ordering::SeqCst);
    assert!(peak > 1 && peak <= 8, "unexpected peak concurrency: {peak}");
    assert_eq!(store.list_pending()?.len(), 2);

    endpoint
        .state
        .fail_channels
        .lock()
        .map_err(|_| SpineError::Validation("fail set poisoned".into()))?
        .clear();
    let retried = flush_pending(&store, &client, 400).await?;
    assert_eq!(retried, 2);
    assert!(store.list_pending()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn perf_flush_pending_propagates_first_db_error() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let endpoint = MockEndpoint::start(&[], 10, Some(store.clone())).await?;
    let client = endpoint.client();
    for idx in 0..10 {
        store.open_degraded_incident(&format!("sab-{idx}"), "degraded", 2, 500 + idx)?;
    }
    let err = flush_pending(&store, &client, 600)
        .await
        .expect_err("sabotaged state transition must return Conflict");
    assert!(matches!(err, SpineError::Conflict(_)), "got {err:?}");
    Ok(())
}
