//! End-to-end tests for the crash-safe degraded-turn alert outbox, delivery
//! sender, and nullable-cost usage ledger.
//!
//! Every test drives the real SQLite-backed [`SpineStore`] / [`UsageLedger`]
//! against a loopback Axum stand-in for the Telegram `sendMessage` API. The
//! stand-in records every payload it receives and can be configured to return
//! `200 OK`, a constant `500`, or a bounded sequence of `500`s followed by
//! `200 OK`.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use sage_spine::alert_machine::{IncidentState, OutboxState};
use sage_spine::ledger::{UsageCall, UsageLedger};
use sage_spine::sender::{flush_pending, DeliveryTarget, HttpAlertClient};
use sage_spine::store::{AlertOutboxRow, SpineStore};
use sage_spine::telemetry;

// ---------------------------------------------------------------------------
// Loopback Axum Telegram stand-in
// ---------------------------------------------------------------------------

/// How the stand-in replies to the next delivery attempt.
#[derive(Debug, Clone, Copy)]
enum ResponseMode {
    /// Always answer `200 OK`.
    Ok,
    /// Always answer `500 Internal Server Error`.
    Fail500,
    /// Answer `500` for the first `failures` attempts, then `200 OK`.
    FailSequenceThenOk { failures: usize },
}

/// A single delivery body observed by the stand-in.
#[derive(Debug, Clone, Default)]
struct ReceivedPayload {
    outbox_id: String,
    channel_key: String,
    text: String,
    client_msg_id: String,
}

struct StandInState {
    mode: ResponseMode,
    received: Vec<ReceivedPayload>,
    next_message_id: u64,
}

/// A running `127.0.0.1:0` Axum server that impersonates Telegram.
struct TelegramStandIn {
    addr: SocketAddr,
    state: Arc<Mutex<StandInState>>,
    handle: tokio::task::JoinHandle<()>,
}

impl TelegramStandIn {
    async fn start(mode: ResponseMode) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("bind loopback Telegram stand-in")?;
        let addr = listener
            .local_addr()
            .context("read loopback Telegram stand-in address")?;
        let state = Arc::new(Mutex::new(StandInState {
            mode,
            received: Vec::new(),
            next_message_id: 1,
        }));

        let app = Router::new()
            .fallback(stand_in_handler)
            .with_state(Arc::clone(&state));

        let handle = tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                eprintln!("loopback Telegram stand-in stopped: {err}");
            }
        });

        Ok(Self {
            addr,
            state,
            handle,
        })
    }

    /// A valid, request-agnostic endpoint URL. The stand-in serves any path so
    /// it also accepts Telegram-style `/bot<token>/sendMessage` URLs.
    fn endpoint_url(&self) -> String {
        format!("http://{}/bot-test-token/sendMessage", self.addr)
    }

    fn request_count(&self) -> usize {
        match self.state.lock() {
            Ok(state) => state.received.len(),
            Err(poisoned) => poisoned.into_inner().received.len(),
        }
    }

    fn payloads(&self) -> Vec<ReceivedPayload> {
        match self.state.lock() {
            Ok(state) => state.received.clone(),
            Err(poisoned) => poisoned.into_inner().received.clone(),
        }
    }
}

impl Drop for TelegramStandIn {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn stand_in_handler(
    State(state): State<Arc<Mutex<StandInState>>>,
    headers: HeaderMap,
    uri: Uri,
    body: String,
) -> Response {
    let mut state = match state.lock() {
        Ok(state) => state,
        Err(poisoned) => poisoned.into_inner(),
    };

    state.received.push(parse_payload(&headers, &uri, &body));

    let fail = match &mut state.mode {
        ResponseMode::Ok => false,
        ResponseMode::Fail500 => true,
        ResponseMode::FailSequenceThenOk { failures } => {
            if *failures == 0 {
                false
            } else {
                *failures -= 1;
                true
            }
        }
    };

    if fail {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "ok": false,
                "error_code": 500,
                "description": "forced loopback failure",
            })),
        )
            .into_response();
    }

    let message_id = state.next_message_id;
    state.next_message_id = state.next_message_id.saturating_add(1);
    let remote_msg_id = format!("loopback-{message_id}");

    // Return a superset of the shapes a Telegram-compatible sender may expect:
    // Telegram's `result.message_id`, plus flat `message_id` / `remote_msg_id`.
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "result": {
                "message_id": message_id,
                "text": "delivered",
            },
            "message_id": message_id,
            "remote_msg_id": remote_msg_id,
        })),
    )
        .into_response()
}

fn parse_payload(headers: &HeaderMap, uri: &Uri, body: &str) -> ReceivedPayload {
    let value: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);

    let outbox_id = json_string(&value, &["outbox_id", "outboxId", "alert_outbox_id"])
        .or_else(|| header_string(headers, &["x-outbox-id", "x-sage-outbox-id"]))
        .or_else(|| query_string(uri, &["outbox_id", "outboxId"]))
        .or_else(|| form_string(body, &["outbox_id", "outboxId"]))
        .unwrap_or_default();

    // `chat_id` is the Telegram-native spelling of the destination; treat it
    // as a fallback for the Sage `channel_key` without letting it shadow the
    // explicit channel field.
    let channel_key = json_string(&value, &["channel_key", "channelKey", "chat_id", "chatId"])
        .or_else(|| header_string(headers, &["x-channel-key", "x-sage-channel-key"]))
        .or_else(|| query_string(uri, &["channel_key", "channelKey", "chat_id", "chatId"]))
        .or_else(|| form_string(body, &["channel_key", "channelKey", "chat_id"]))
        .unwrap_or_default();

    let text = json_string(&value, &["text", "message", "summary", "content"])
        .or_else(|| query_string(uri, &["text", "message", "summary", "content"]))
        .or_else(|| form_string(body, &["text", "message", "summary", "content"]))
        .unwrap_or_default();

    let client_msg_id = json_string(
        &value,
        &[
            "client_msg_id",
            "clientMsgId",
            "client_message_id",
            "clientMessageId",
            "idempotency_key",
            "idempotencyKey",
        ],
    )
    .or_else(|| {
        header_string(
            headers,
            &[
                "x-client-msg-id",
                "x-sage-client-msg-id",
                "idempotency-key",
                "x-idempotency-key",
            ],
        )
    })
    .or_else(|| query_string(uri, &["client_msg_id", "clientMsgId", "idempotency_key"]))
    .or_else(|| form_string(body, &["client_msg_id", "clientMsgId", "idempotency_key"]))
    .unwrap_or_default();

    ReceivedPayload {
        outbox_id,
        channel_key,
        text,
        client_msg_id,
    }
}

/// Find the first string value for `keys` anywhere in a JSON document, so
/// payloads wrapped in a `params`/`alert`/`message` object still resolve.
fn json_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    if let Some(found) = keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }) {
        return Some(found);
    }

    match value {
        serde_json::Value::Array(items) => items.iter().find_map(|item| json_string(item, keys)),
        serde_json::Value::Object(map) => map.values().find_map(|item| json_string(item, keys)),
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => None,
    }
}

fn header_string(headers: &HeaderMap, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    })
}

fn query_string(uri: &Uri, names: &[&str]) -> Option<String> {
    let query = uri.query()?;
    pairs_string(query, names)
}

fn form_string(body: &str, names: &[&str]) -> Option<String> {
    // Only meaningful for `application/x-www-form-urlencoded` bodies; a JSON
    // body simply yields no matching keys.
    pairs_string(body, names)
}

fn pairs_string(input: &str, names: &[&str]) -> Option<String> {
    input.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if names.contains(&name) {
            Some(percent_decode(value))
        } else {
            None
        }
    })
}

/// Minimal percent-decoding (with `+` treated as a space) for form/query
/// values. Pure byte-wise work so it never panics on non-UTF-8 boundaries.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                match (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high << 4) | low);
                        index += 3;
                    }
                    _ => {
                        out.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn test_target(stand_in: &TelegramStandIn) -> DeliveryTarget {
    DeliveryTarget {
        endpoint_url: stand_in.endpoint_url(),
        bot_token: Some("123456:loopback-bot-token".to_owned()),
        chat_id: "424242".to_owned(),
    }
}

fn row_by_id(store: &SpineStore, outbox_id: &str) -> anyhow::Result<AlertOutboxRow> {
    store
        .list_all()?
        .into_iter()
        .find(|row| row.id == outbox_id)
        .ok_or_else(|| anyhow::anyhow!("missing outbox row {outbox_id}"))
}

fn read_receipt(db_path: &Path, outbox_id: &str) -> anyhow::Result<(String, String, i64)> {
    let conn = rusqlite::Connection::open(db_path).context("open db to read receipt")?;
    let receipt = conn.query_row(
        "SELECT client_msg_id, remote_msg_id, recorded_at \
         FROM delivery_receipts WHERE outbox_id = ?1",
        rusqlite::params![outbox_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    )?;
    Ok(receipt)
}

fn usage_call(id: &str, agent_id: &str, cost_usd: Option<f64>, created_at: i64) -> UsageCall {
    UsageCall {
        id: id.to_owned(),
        trace_id: format!("trace-{id}"),
        agent_id: agent_id.to_owned(),
        model: "gpt-4o-mini".to_owned(),
        provider: "openai".to_owned(),
        input_tokens: 120,
        output_tokens: 30,
        cost_usd,
        created_at,
    }
}

// ---------------------------------------------------------------------------
// Delivery / outbox invariants
// ---------------------------------------------------------------------------

#[tokio::test]
async fn normal_delivery_writes_receipt_and_clears_owed() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let stand_in = TelegramStandIn::start(ResponseMode::Ok).await?;
    let client = HttpAlertClient::new(test_target(&stand_in));
    let summary = "degraded: primary database unavailable";

    let outbox_id;
    {
        let store = SpineStore::open(&db_path)?;
        let row = store.open_degraded_incident("chan-normal", summary, 3, 1_000)?;
        outbox_id = row.id.clone();

        flush_pending(&store, &client, 1_001).await?;

        let delivered = row_by_id(&store, &outbox_id)?;
        assert_eq!(delivered.outbox_state, OutboxState::Delivered);
        assert!(!delivered.owed, "delivered row must no longer be owed");
        assert_eq!(delivered.sends, 1);
        assert!(store.list_pending()?.is_empty());
    }

    assert_eq!(stand_in.request_count(), 1, "exactly one HTTP request");
    let payloads = stand_in.payloads();
    let payload = payloads
        .first()
        .ok_or_else(|| anyhow::anyhow!("stand-in received no payload"))?;
    assert_eq!(payload.outbox_id, outbox_id);
    assert_eq!(payload.channel_key, "chan-normal");
    assert!(
        payload.text.contains(summary),
        "delivered text must carry the degraded summary, got {:?}",
        payload.text
    );
    assert!(
        !payload.client_msg_id.is_empty(),
        "client_msg_id propagated"
    );

    let (client_msg_id, remote_msg_id, _recorded_at) = read_receipt(&db_path, &outbox_id)?;
    assert_eq!(client_msg_id, payload.client_msg_id);
    assert!(!remote_msg_id.is_empty());
    assert_eq!(stand_in.request_count(), 1, "no duplicate HTTP request");

    // Reopen the database, recover, and flush again: a delivered row is
    // settled and must never be resent (AtMostOnceOutsideCrash).
    let reopened = SpineStore::open(&db_path)?;
    assert_eq!(reopened.recover_after_restart(1_100)?, 0);
    let resent = flush_pending(&reopened, &client, 1_101).await?;
    assert_eq!(resent, 0, "nothing left to flush after delivery");
    assert_eq!(stand_in.request_count(), 1, "no resend after reopen");

    let still = row_by_id(&reopened, &outbox_id)?;
    assert_eq!(still.outbox_state, OutboxState::Delivered);
    assert!(!still.owed);
    Ok(())
}

#[tokio::test]
async fn healthy_turn_never_clears_pending_outbox() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let stand_in = TelegramStandIn::start(ResponseMode::Ok).await?;
    let client = HttpAlertClient::new(test_target(&stand_in));
    let summary = "degraded: cache miss storm";

    let store = SpineStore::open(&db_path)?;
    let row = store.open_degraded_incident("chan-healthy", summary, 3, 10)?;

    // A healthy turn closes the incident but must not cancel the owed alert.
    store.mark_healthy("chan-healthy", 11)?;
    let after_close = row_by_id(&store, &row.id)?;
    assert_eq!(after_close.incident_state, IncidentState::Closed);
    assert_eq!(after_close.outbox_state, OutboxState::Pending);
    assert!(after_close.owed);
    assert_eq!(store.list_pending()?.len(), 1);

    flush_pending(&store, &client, 12).await?;

    let delivered = row_by_id(&store, &row.id)?;
    assert_eq!(delivered.outbox_state, OutboxState::Delivered);
    assert!(!delivered.owed);
    assert_eq!(delivered.sends, 1);
    assert_eq!(stand_in.request_count(), 1);

    let payloads = stand_in.payloads();
    let payload = payloads
        .first()
        .ok_or_else(|| anyhow::anyhow!("stand-in received no payload"))?;
    assert_eq!(payload.outbox_id, row.id);
    assert_eq!(payload.channel_key, "chan-healthy");
    assert!(
        payload.text.contains(summary),
        "delivered text must carry the degraded summary, got {:?}",
        payload.text
    );
    Ok(())
}

#[tokio::test]
async fn http_500_retries_then_succeeds_within_bound() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let stand_in = TelegramStandIn::start(ResponseMode::FailSequenceThenOk { failures: 2 }).await?;
    let client = HttpAlertClient::new(test_target(&stand_in));

    let store = SpineStore::open(&db_path)?;
    let row = store.open_degraded_incident("chan-flaky", "degraded: flaky gateway", 3, 10)?;

    // Attempt 1 and 2 get HTTP 500: the row returns to Pending, still owed.
    for expected_sends in 1..=2u32 {
        let _ = flush_pending(&store, &client, 10 + i64::from(expected_sends)).await;
        assert_eq!(stand_in.request_count(), expected_sends as usize);
        let retry = row_by_id(&store, &row.id)?;
        assert_eq!(retry.outbox_state, OutboxState::Pending);
        assert_eq!(retry.sends, expected_sends);
        assert!(retry.owed, "a failed send is still owed");
    }

    // Attempt 3 gets HTTP 200 and settles the row.
    flush_pending(&store, &client, 20).await?;
    assert_eq!(stand_in.request_count(), 3);

    let delivered = row_by_id(&store, &row.id)?;
    assert_eq!(delivered.outbox_state, OutboxState::Delivered);
    assert!(!delivered.owed);
    assert_eq!(delivered.sends, 3);
    assert!(store.list_pending()?.is_empty());

    let (client_msg_id, _, _) = read_receipt(&db_path, &row.id)?;
    assert!(!client_msg_id.is_empty());
    Ok(())
}

#[tokio::test]
async fn exhausted_retries_abandon_and_clear_owed_allowing_future_incident() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let stand_in = TelegramStandIn::start(ResponseMode::Fail500).await?;
    let client = HttpAlertClient::new(test_target(&stand_in));

    let store = SpineStore::open(&db_path)?;
    let row = store.open_degraded_incident("chan-exhausted", "degraded: api down", 2, 100)?;

    // Two failed flushes spend the whole send budget but leave the row Pending.
    for expected_sends in 1..=2u32 {
        let _ = flush_pending(&store, &client, 100 + i64::from(expected_sends)).await;
        assert_eq!(stand_in.request_count(), expected_sends as usize);
        let retry = row_by_id(&store, &row.id)?;
        assert_eq!(retry.outbox_state, OutboxState::Pending);
        assert_eq!(retry.sends, expected_sends);
        assert!(retry.owed);
    }

    // The next flush cannot send again, so it abandons the row and clears owed.
    let _ = flush_pending(&store, &client, 110).await;
    assert_eq!(
        stand_in.request_count(),
        2,
        "abandoning must not issue another HTTP request"
    );

    let abandoned = row_by_id(&store, &row.id)?;
    assert_eq!(abandoned.outbox_state, OutboxState::Abandoned);
    assert!(!abandoned.owed, "abandoned row is settled");
    assert_eq!(abandoned.sends, 2);
    assert!(store.list_pending()?.is_empty());

    // Closing the incident settles it, then the same channel may raise a
    // fresh incident whose send budget is reset (EventuallySettled /
    // SendsBounded).
    store.mark_healthy("chan-exhausted", 120)?;
    let fresh = store.open_degraded_incident("chan-exhausted", "degraded again", 2, 130)?;
    assert_ne!(fresh.id, row.id);
    assert_eq!(fresh.outbox_state, OutboxState::Pending);
    assert_eq!(fresh.incident_state, IncidentState::Open);
    assert_eq!(fresh.sends, 0);
    assert_eq!(fresh.ambiguous, 0);
    assert!(fresh.owed);
    Ok(())
}

#[tokio::test]
async fn crash_in_sent_or_arrived_recovers_after_reopen() -> anyhow::Result<()> {
    run_crash_recovery_case(false).await?;
    run_crash_recovery_case(true).await?;
    Ok(())
}

async fn run_crash_recovery_case(crash_after_arrived: bool) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let stand_in = TelegramStandIn::start(ResponseMode::Ok).await?;
    let client = HttpAlertClient::new(test_target(&stand_in));

    let outbox_id;
    {
        let store = SpineStore::open(&db_path)?;
        let row = store.open_degraded_incident("chan-crash", "degraded: crash window", 3, 100)?;
        outbox_id = row.id.clone();
        let sent = store.begin_send(&row.id, 101)?;
        assert_eq!(sent.outbox_state, OutboxState::Sent);
        if crash_after_arrived {
            let arrived = store.mark_arrived(&row.id, 102)?;
            assert_eq!(arrived.outbox_state, OutboxState::Arrived);
        }
        // Dropping the store without a receipt simulates a crash mid-delivery.
    }
    assert_eq!(stand_in.request_count(), 0, "crash before any HTTP attempt");

    let reopened = SpineStore::open(&db_path)?;
    assert_eq!(reopened.recover_after_restart(200)?, 1);

    let recovered = row_by_id(&reopened, &outbox_id)?;
    assert_eq!(recovered.outbox_state, OutboxState::Pending);
    assert_eq!(recovered.ambiguous, 1);
    assert_eq!(recovered.sends, 1);
    assert!(recovered.owed, "OwedIsDurable across the crash");

    flush_pending(&reopened, &client, 201).await?;

    let delivered = row_by_id(&reopened, &outbox_id)?;
    assert_eq!(delivered.outbox_state, OutboxState::Delivered);
    assert!(!delivered.owed);
    assert_eq!(delivered.sends, 2);
    assert_eq!(delivered.ambiguous, 1);
    assert_eq!(stand_in.request_count(), 1);

    let (client_msg_id, _, _) = read_receipt(&db_path, &outbox_id)?;
    assert!(!client_msg_id.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Nullable-cost usage ledger and telemetry redaction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn usage_ledger_preserves_null_unknown_cost_and_redacts_telemetry() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let ledger_path = dir.path().join("usage.db");
    let agent_id = "agent-ledger";

    {
        let ledger = UsageLedger::open(&ledger_path)?;
        ledger.record_call(&usage_call("call-known", agent_id, Some(0.042), 1_000))?;
        ledger.record_call(&usage_call("call-zero", agent_id, Some(0.0), 1_001))?;
        ledger.record_call(&usage_call("call-unknown", agent_id, None, 1_002))?;
    }

    // Reopening the ledger must keep a NULL cost as NULL, never coerce to 0.0.
    let reopened = UsageLedger::open(&ledger_path)?;
    let rollup = reopened.rollup(Some(agent_id))?;
    assert_eq!(rollup.total_calls, 3);
    assert_eq!(rollup.unknown_cost_calls, 1);
    assert!(
        (rollup.known_cost_usd - 0.042).abs() < 1e-9,
        "known cost sum was {}",
        rollup.known_cost_usd
    );

    let calls = reopened.list_calls(Some(agent_id), 10)?;
    let unknown = calls
        .iter()
        .find(|call| call.id == "call-unknown")
        .ok_or_else(|| anyhow::anyhow!("unknown-cost call missing after reopen"))?;
    assert_eq!(unknown.cost_usd, None, "unknown cost stays SQL NULL");

    let zero = calls
        .iter()
        .find(|call| call.id == "call-zero")
        .ok_or_else(|| anyhow::anyhow!("zero-cost call missing after reopen"))?;
    assert_eq!(zero.cost_usd, Some(0.0), "a real zero cost is not NULL");

    let known = calls
        .iter()
        .find(|call| call.id == "call-known")
        .ok_or_else(|| anyhow::anyhow!("known-cost call missing after reopen"))?;
    assert_eq!(known.cost_usd, Some(0.042));

    // Telemetry must redact bot tokens and bearer credentials from every
    // emitted attribute, including nested JSON events.
    let bot_token = "123456:AAH-super-secret-bot-token";
    let bearer = "Bearer sk-live-super-secret";
    let secrets = [bot_token, bearer];

    let system_val = format!("telegram bot {bot_token}");
    let model_val = format!("model via {bearer}");
    let badge_val = format!("badge {bot_token}");
    let outcome_val = format!("outcome {bearer}");
    let span = telemetry::build_gen_ai_span(
        telemetry::GenAiSpanParams {
            trace_id: "trace-secret",
            agent_id: "agent-secret",
            turn_id: "turn-secret",
            system: &system_val,
            model: &model_val,
            input_tokens: 120,
            output_tokens: 30,
            badge_session: Some(&badge_val),
            outcome: &outcome_val,
            secrets: &secrets,
        },
        42,
    );

    let system = span
        .attrs
        .get(telemetry::ATTR_GEN_AI_SYSTEM)
        .ok_or_else(|| anyhow::anyhow!("missing gen_ai.system attribute"))?;
    assert!(system.contains("[REDACTED]"));
    assert!(!system.contains(bot_token));

    let emitted = serde_json::to_string(&span).context("serialize redacted span")?;
    assert!(!emitted.contains(bot_token), "bot token leaked: {emitted}");
    assert!(!emitted.contains(bearer), "bearer leaked: {emitted}");
    assert!(emitted.contains("[REDACTED]"));

    let mut event = serde_json::json!({
        "endpoint": format!("https://api.telegram.org/bot{bot_token}/sendMessage"),
        "headers": {"authorization": bearer},
        "nested": [format!("token={bot_token}"), 7],
    });
    telemetry::scrub_json(&mut event, &secrets);
    let event_json = serde_json::to_string(&event).context("serialize redacted event")?;
    assert!(!event_json.contains(bot_token));
    assert!(!event_json.contains(bearer));
    assert!(event_json.contains("[REDACTED]"));

    Ok(())
}

#[test]
fn cli_ledger_record_call_rejects_non_finite_and_negative_cost() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let db_path = dir.path().join("spine.db");
    let bin = env!("CARGO_BIN_EXE_spine");

    for bad_cost in ["inf", "-inf", "NaN", "-0.01"] {
        let output = std::process::Command::new(bin)
            .arg("--db")
            .arg(&db_path)
            .args([
                "ledger-record-call",
                "--trace-id",
                "trace-bad",
                "--agent-id",
                "agent-bad",
                "--model",
                "gpt-4o",
                "--provider",
                "openai",
                "--input-tokens",
                "10",
                "--output-tokens",
                "5",
                "--cost-usd",
                bad_cost,
            ])
            .output()?;
        assert!(
            !output.status.success(),
            "expected failure for --cost-usd {bad_cost}"
        );
    }

    assert!(!db_path.exists(), "invalid CLI cost must not create DB");
    Ok(())
}
