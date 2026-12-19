# Reference: CLI and store API

This page is the observed contract for the `spine` binary and the `sage_spine`
library. Symbol names, flags, JSON fields, state values, and defaults are
taken from `src/**/*.rs`; requirement wording is taken from `SPEC.md` (ADR-0051
and ADR-0039).

## Crate layout

| Item | Value |
| --- | --- |
| Package | `sage-spine` `0.1.0`, edition 2021, `Apache-2.0` (`NOTICE` attribution) |
| Library | `sage_spine` (`src/lib.rs`) |
| Binary | `spine` (`src/bin/spine.rs`) |
| Description | Event spine telemetry, crash-safe degraded-turn alert outbox (ADR-0051), and nullable usage ledger (ADR-0039) |

`src/lib.rs` declares `#![forbid(unsafe_code)]` and
`#![deny(clippy::unwrap_used)]`, publishes modules `alert_machine`, `cli`,
`error`, `ledger`, `sender`, `store`, and `telemetry`, and re-exports only
`Result`, `SpineError`, `UsageLedger`, and `SpineStore`. The binary is a thin
`#[tokio::main]` wrapper: `Ok(())` exits `0`; a runtime error prints
`spine: {error:#}` to stderr and exits `1`. Clap usage errors exit `2`
(help/version exit `0`) before `run` returns.

### Errors (`src/error.rs`)

`pub type Result<T> = std::result::Result<T, SpineError>` using `thiserror`:

| Variant | Display prefix | Source |
| --- | --- | --- |
| `Validation(String)` | `validation error: …` | Guard and invariant failures |
| `Conflict(String)` | `conflict: …` | Guarded-transition and uniqueness failures |
| `NotFound(String)` | `not found: …` | Missing outbox row or open incident |
| `Delivery(String)` | `delivery failed: …` | HTTP transport / non-2xx failures (scrubbed) |
| `Sqlite(rusqlite::Error)` (`#[from]`) | `storage error: …` | SQLite |
| `Serde(serde_json::Error)` (`#[from]`) | `serialization error: …` | JSON |
| `Io(std::io::Error)` (`#[from]`) | `io error: …` | Filesystem |

The CLI uses `anyhow::Result` and propagates errors with `?` (plus context when
creating the database directory).

## CLI (`src/cli.rs`)

Clap-derived (`name = "spine"`, `subcommand_required = true`, version from the
crate). Global option:

| Flag | Type | Default | Notes |
| --- | --- | --- | --- |
| `--db` | path | `~/.sage/spine/spine.db`, else `.sage/spine/spine.db` | `global = true`, env `SAGE_SPINE_DB`. Parent directory is created if missing. |

Every successful command prints exactly one line of compact JSON to stdout.

### `alert-open`

| Flag | Type | Default |
| --- | --- | --- |
| `--channel` | string, required | — |
| `--summary` | string, required | — |
| `--max-sends` | `u32` | `3` (`DEFAULT_MAX_SENDS`) |

Narrows to `SpineStore::open_degraded_incident`. Output: the `AlertOutboxRow`
object. Empty (whitespace-only) channel/summary or `max_sends = 0` is a
`Validation` error (`"max_sends must be at least 1"`). A channel with an open
incident or unsettled outbox is a `Conflict`.

### `alert-healthy`

| Flag | Type |
| --- | --- |
| `--channel` | string, required |

Closes the incident only; output `{"channel": <channel>, "status": "healthy"}`.
No open incident for the channel is a `NotFound` error.

### `alert-recover`

No flags. Output `{"recovered": <rows>}` where rows are `sent`/`arrived` rows
returned to `pending` with `ambiguous += 1`.

### `alert-flush`

| Flag | Type |
| --- | --- |
| `--endpoint` | string, required (used verbatim as the POST URL) |
| `--chat-id` | string, required |
| `--bot-token` | string, optional |

Output `{"delivered": <count>}`. See delivery rules below.

### `alert-list`

No flags. Output: array of `AlertOutboxRow`, ordered by `created_at ASC, id ASC`.

### `ledger-record-call`

| Flag | Type |
| --- | --- |
| `--trace-id`, `--agent-id`, `--model`, `--provider` | string, required |
| `--input-tokens`, `--output-tokens` | `i64`, required |
| `--cost-usd` | `f64`, optional (omit ⇒ SQL `NULL`) |

The CLI generates `id` via `Uuid::now_v7()` and `created_at` via
`Utc::now().timestamp_millis()`. Output: the stored `UsageCall` object.

### `ledger-rollup`

`--agent-id` optional (`Option<String>`). Output: one `UsageRollup` object.

### `ledger-list`

`--agent-id` optional; `--limit` (`usize`, default `50`). Output: array of
`UsageCall`, newest first (`created_at DESC, id DESC`).

## Alert state machine (`src/alert_machine.rs`)

`DEFAULT_MAX_SENDS = 3`. There is no `Mem` value/state anywhere in the code.

### States

`IncidentState` (serde `snake_case`): `Open` (`"open"`), `Closed` (`"closed"`).

`OutboxState` (serde `snake_case`): `None` (`"none"`), `Pending` (`"pending"`),
`Sent` (`"sent"`), `Arrived` (`"arrived"`), `Stale` (`"stale"`),
`Delivered` (`"delivered"`), `Abandoned` (`"abandoned"`). `parse` accepts only
these lowercase strings; anything else is a `Validation` error.

`AlertChannelModel` fields: `up: bool`, `incident`, `outbox`, `sends: u32`,
`max_sends: u32`, `owed: bool`, `told: u32`, `ambiguous: u32`.
`AlertChannelModel::new(max)` starts `up=true, incident=Closed, outbox=None,
sends=0, owed=false, told=0, ambiguous=0` and clamps `max_sends` with
`max.max(1)` — so `new(0)` yields `1`, unlike the store, which rejects `0`.

### Events and transitions

`AlertEvent::ALL` lists, in source order: `Degraded`, `Healthy`, `Send`,
`Abandon`, `Arrive`, `Receipt`, `Fail`, `Crash`, `Recover`. `step` rejects a
guard failure with `Validation` and leaves the model unchanged; `can_step`
probes by cloning. `check_invariants` reports all violations together in one
`Validation` error.

| Event | Guard | Effect |
| --- | --- | --- |
| `Degraded` | `incident == Closed` and `outbox ∈ {None, Delivered, Abandoned}` | `incident=Open, outbox=Pending, sends=0, owed=true, told=0, ambiguous=0` |
| `Healthy` | `incident == Open` | `incident=Closed`; outbox, `owed`, counters unchanged |
| `Send` | `up && outbox == Pending && sends < max_sends` | `outbox=Sent, sends+=1` |
| `Abandon` | `up && outbox == Pending && sends >= max_sends` | `outbox=Abandoned, owed=false` |
| `Arrive` | `up && outbox == Sent` | `outbox=Arrived, told+=1` |
| `Receipt` | `up && outbox == Arrived` | `outbox=Delivered, owed=false` |
| `Fail` | `up && outbox == Sent` | `outbox=Pending` |
| `Crash` | `up` (was up) | `up=false`; `Sent`/`Arrived` → `Stale` |
| `Recover` | `!up` | `up=true`; `Stale` → `Pending, ambiguous+=1`; settled rows never resent |

### Invariants checked by `check_invariants`

1. `OwedIsDurable`: `owed ⇒ outbox ∈ {Pending, Sent, Arrived, Stale}`.
2. `AtMostOnceOutsideCrash`: `ambiguous == 0 ⇒ told <= 1`.
3. `SendsBounded`: `sends <= max_sends + ambiguous`.
4. `EventuallySettled`: `outbox ∈ {Delivered, Abandoned} ⇒ !owed`.

## Store (`src/store.rs`)

`SpineStore { conn: Arc<Mutex<Connection>> }` (connection field is
`pub(crate)`). Open with `SpineStore::open(path)` or `open_in_memory()`.

Initialization (both `SpineStore` and `UsageLedger`): `busy_timeout = 5000 ms`,
`journal_mode = WAL`, `synchronous = NORMAL`, `foreign_keys = ON`. The alert
store propagates pragma errors; the ledger treats the WAL pragma as
best-effort (`let _ =`) and propagates the rest.

### `AlertOutboxRow`

```json
{
  "id": "<uuidv7 outbox id>",
  "channel_key": "ops",
  "incident_id": "<uuidv7 incident id>",
  "summary": "degraded: …",
  "outbox_state": "pending",
  "incident_state": "open",
  "sends": 0,
  "max_sends": 3,
  "owed": true,
  "ambiguous": 0,
  "created_at": 1700000000000,
  "updated_at": 1700000000000
}
```

`DeliveryReceipt`: `{ outbox_id, client_msg_id, remote_msg_id, recorded_at }`.

### Schema (alert store)

Table `alert_outbox`:

| Column | Type / constraint |
| --- | --- |
| `id` | `TEXT PRIMARY KEY` |
| `channel_key`, `incident_id`, `summary` | `TEXT NOT NULL` |
| `outbox_state` | `TEXT NOT NULL CHECK IN ('none','pending','sent','arrived','stale','delivered','abandoned')` |
| `incident_state` | `TEXT NOT NULL CHECK IN ('open','closed')` |
| `sends` | `INTEGER NOT NULL DEFAULT 0` |
| `max_sends` | `INTEGER NOT NULL CHECK (max_sends >= 1)` |
| `owed` | `INTEGER NOT NULL CHECK (owed IN (0,1))` |
| `ambiguous` | `INTEGER NOT NULL DEFAULT 0` |
| `created_at`, `updated_at` | `INTEGER NOT NULL` (millisecond timestamps supplied by callers) |

Partial unique index `idx_outbox_active_channel` on `channel_key`
`WHERE incident_state = 'open' OR outbox_state IN ('pending','sent','arrived','stale')`
— one active row per channel, enforced by SQLite as well as by the pre-check.

Table `delivery_receipts`: `outbox_id TEXT PRIMARY KEY REFERENCES
alert_outbox(id) ON DELETE RESTRICT`, `client_msg_id TEXT NOT NULL UNIQUE`,
`remote_msg_id TEXT NOT NULL`, `recorded_at INTEGER NOT NULL`.

There is no separate `incidents` table in the code; incident state is the
`incident_state` column on `alert_outbox` (see the
[explanation](../explanation/architecture-and-invariants.md) discrepancy notes).

### Methods

All timestamps (`now: i64`) and ids are caller-supplied except the two UUIDv7
values generated by `open_degraded_incident`. Mutations run in
`IMMEDIATE` transactions.

| Method | Guard / behavior | Returns |
| --- | --- | --- |
| `open_degraded_incident(channel_key, summary, max_sends, now)` | Non-empty channel/summary; `max_sends >= 1`; no active row for channel. Inserts `pending/open/sends=0/owed=1/ambiguous=0` | `AlertOutboxRow` |
| `mark_healthy(channel_key, now)` | Row with `incident_state='open'` for channel; sets it `closed` only | `()` (`NotFound` if none open) |
| `recover_after_restart(now)` | `sent`/`arrived` → `pending`, `ambiguous+=1` | `usize` recovered count |
| `list_pending()` | `outbox_state='pending'`, order `created_at, id` | `Vec<AlertOutboxRow>` |
| `list_all()` | All rows, same order | `Vec<AlertOutboxRow>` |
| `begin_send(id, now)` | `pending && sends < max_sends` → `sent, sends+=1` | `AlertOutboxRow` |
| `mark_arrived(id, now)` | `sent` → `arrived` | `AlertOutboxRow` |
| `record_receipt(id, client_msg_id, remote_msg_id, now)` | `arrived` → `delivered, owed=0` **and** receipt insert, one transaction | `DeliveryReceipt` |
| `mark_send_failed(id, now)` | `sent` → `pending` | `AlertOutboxRow` |
| `abandon_pending(id, now)` | `pending && sends >= max_sends` → `abandoned, owed=0` | `AlertOutboxRow` |

Guard failures: empty id/channel/summary → `Validation`; missing row →
`NotFound`; existing row failing the guard → `Conflict` with the action name and
current `outbox_state`, `incident_state`, `sends`, `max_sends`, `owed`.
Duplicate `client_msg_id` in `record_receipt` is a `Conflict` and rolls back
the `delivered` transition with it (the row stays `arrived` and owed).

## Sender (`src/sender.rs`)

`DELIVERY_TIMEOUT = 5s` (per attempt).

`DeliveryTarget { endpoint_url: String, bot_token: Option<String>, chat_id:
String }`. `HttpAlertClient { target, http }`; `new` builds a client with the
timeout and falls back to `Client::new()` if the builder fails.

`client_msg_id(row) -> "<row.id>:attempt:<row.sends>"` (uses the incremented
`sends` after `begin_send`, so each attempt has a distinct key).

`deliver(row)`:

- JSON body: `{ "chat_id", "text" (= summary), "outbox_id", "incident_id",
  "channel_key", "client_msg_id" }`.
- Headers: `Idempotency-Key: <client_msg_id>`; `Authorization: Bearer <token>`
  only if the token is `Some` and non-empty.
- Non-2xx, transport error, or body-read error ⇒ `SpineError::Delivery` with
  the bot token scrubbed to `[REDACTED]` when present.
- 2xx ⇒ remote id from `/message_id` (string or number), else
  `/result/message_id`, else `"ok"` (including non-JSON bodies).

`flush_pending(store, client, now) -> usize` (delivered count): snapshots
`list_pending()`; abandons exhausted rows without HTTP; otherwise
`begin_send` → `deliver` → `mark_arrived` + `record_receipt` on success, or
`mark_send_failed` on delivery error (the delivery error itself is discarded;
store errors propagate).

## Ledger (`src/ledger.rs`, ADR-0039)

`UsageLedger::open(path)` / `open_in_memory()`. Tables are SQLite `STRICT`:

`usage_calls`:

| Column | Type / constraint |
| --- | --- |
| `id` | `TEXT PRIMARY KEY` |
| `trace_id`, `agent_id`, `model`, `provider` | `TEXT NOT NULL` |
| `input_tokens`, `output_tokens` | `INTEGER NOT NULL CHECK (>= 0)` |
| `cost_usd` | `REAL` — nullable; unknown cost is SQL `NULL` |
| `created_at` | `INTEGER NOT NULL` |

`usage_tool_results`: `id TEXT PRIMARY KEY`, `call_id TEXT NOT NULL
REFERENCES usage_calls(id) ON DELETE CASCADE`, `trace_id`, `agent_id`,
`tool_name` (`TEXT NOT NULL`), `ok INTEGER NOT NULL CHECK (ok IN (0,1))`,
`duration_ms INTEGER NOT NULL CHECK (>= 0)`, `created_at INTEGER NOT NULL`.

Types:

- `UsageCall { id, trace_id, agent_id, model, provider, input_tokens: i64,
  output_tokens: i64, cost_usd: Option<f64>, created_at: i64 }`
- `UsageToolResult { id, call_id, trace_id, agent_id, tool_name, ok: bool,
  duration_ms: i64, created_at: i64 }`
- `UsageRollup { total_calls: u64, total_input_tokens: i64,
  total_output_tokens: i64, known_cost_usd: f64, unknown_cost_calls: u64,
  total_tool_results: u64, failed_tool_results: u64 }`

| Method | Behavior |
| --- | --- |
| `record_call(&UsageCall)` | Inserts the call verbatim (`None` ⇒ `NULL`). DB `CHECK`s still apply. |
| `record_tool_result(&UsageToolResult)` | Inserts a tool result; unknown `call_id` fails the FK. |
| `list_calls(agent_id: Option<&str>, limit: usize)` | Filter by agent (`None` = all), `ORDER BY created_at DESC, id DESC`; oversized limits saturate to `i64::MAX`. |
| `rollup(agent_id: Option<&str>)` | `COUNT`s plus `COALESCE(SUM(cost_usd), 0.0)` as `known_cost_usd` and `SUM(CASE WHEN cost_usd IS NULL …)` as `unknown_cost_calls`; tool totals count `ok = 0` as failed. Negative counts (impossible via the schema) are a `Validation` error. |

`SpineStore` and `UsageLedger` open independent connections and create only
their own tables (`IF NOT EXISTS`). Pointing both at the same `--db` file is
the CLI norm: both schemas coexist in one database.

## Telemetry (`src/telemetry.rs`)

Attribute constants:

| Constant | Value |
| --- | --- |
| `ATTR_GEN_AI_SYSTEM` | `gen_ai.system` |
| `ATTR_GEN_AI_MODEL` | `gen_ai.request.model` |
| `ATTR_GEN_AI_INPUT_TOKENS` | `gen_ai.usage.input_tokens` |
| `ATTR_GEN_AI_OUTPUT_TOKENS` | `gen_ai.usage.output_tokens` |
| `ATTR_SAGE_TRACE_ID` | `sage.trace_id` |
| `ATTR_SAGE_AGENT_ID` | `sage.agent_id` |
| `ATTR_SAGE_TURN_ID` | `sage.turn_id` |
| `ATTR_SAGE_BADGE_SESSION` | `sage.badge.session` |
| `ATTR_SAGE_OUTCOME` | `sage.outcome` |

`SpanEvent { name: String, at: i64, attrs: BTreeMap<String, String> }`.

- `build_turn_span(trace_id, agent_id, turn_id, badge_session: Option<&str>,
  outcome, at)` → name `sage.turn`, 4 attributes (5 with badge session). No
  scrubbing parameters.
- `build_gen_ai_span(trace_id, agent_id, turn_id, system, model, input_tokens:
  i64, output_tokens: i64, badge_session: Option<&str>, outcome, secrets:
  &[&str], at)` → name `gen_ai.request`, 8 attributes (9 with badge session);
  every string attribute is scrubbed with `scrub_text` before emission.
- `scrub_text(input, secrets)`: replaces each non-empty secret with
  `[REDACTED]`; empty secrets are ignored.
- `scrub_json(&mut Value, secrets)`: recurses into arrays and object **values**
  (keys untouched); numbers, booleans, and null are unchanged.

No secret passed to a scrubbing helper appears in the emitted fields. Note the
asymmetry: `build_turn_span` cannot scrub, so callers must only pass
already-safe strings to it.
