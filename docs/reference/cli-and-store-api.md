# CLI and store API reference

Package `sage-spine` 0.1.0 (edition 2021) exports the `sage_spine` library (`src/lib.rs`) and compiles the `spine` executable (`src/bin/spine.rs`). Library code enforces `#![forbid(unsafe_code)]` and `#![deny(clippy::unwrap_used)]`.

## Process flags and exit status

Global option `--db <DB>` (env `SAGE_SPINE_DB`, default `~/.sage/spine/spine.db`, fallback `.sage/spine/spine.db`) is accepted before or after any subcommand, creating missing parent directories automatically.

Successful commands write one line of compact JSON to stdout and exit `0`. Runtime errors print `spine: <error>` on stderr and exit `1`. Argument parsing and value validation errors exit `2`.

## Subcommands

| Subcommand | Options | Output and behavior |
| --- | --- | --- |
| `alert-open` | `--channel <CHANNEL>`, `--summary <SUMMARY>`, `--max-sends <MAX_SENDS>` (`3`) | Opens an incident and inserts a `pending` outbox row (`AlertOutboxRow`); rejects empty strings or `max_sends == 0` with `Validation`, and active channel duplicates with `Conflict` |
| `alert-healthy` | `--channel <CHANNEL>` | Sets `incident_state = "closed"` on the channel's open incident without clearing `owed` (`{"channel":...,"status":"healthy"}`); returns `NotFound` when none is open |
| `alert-recover` | None | Sweeps `sent` and `arrived` rows back to `pending` and increments `ambiguous` (`{"recovered":<count>}`) |
| `alert-flush` | `--endpoint <ENDPOINT>`, `--chat-id <CHAT_ID>`, `--bot-token <BOT_TOKEN>` | Attempts HTTP delivery for each `pending` row in `created_at` order (`{"delivered":<count>}`) |
| `alert-list` | None | Lists all outbox rows ordered by `created_at ASC, id ASC` as a JSON array |
| `ledger-record-call` | `--trace-id`, `--agent-id`, `--model`, `--provider`, `--input-tokens`, `--output-tokens`, optional `--cost-usd` | Validates `--cost-usd` (`is_finite() && cost >= 0.0`, else exit `2`), assigns UUIDv7 `id` and UTC ms `created_at`, writes `usage_calls`, prints `UsageCall` |
| `ledger-rollup` | Optional `--agent-id` | Aggregates `total_calls`, `total_input_tokens`, `total_output_tokens`, `known_cost_usd`, `unknown_cost_calls`, `total_tool_results`, `failed_tool_results` as `UsageRollup` |
| `ledger-list` | Optional `--agent-id`, `--limit <LIMIT>` (`50`) | Lists calls ordered `created_at DESC, id DESC` as a JSON array |

## Errors (`src/error.rs`)

`pub type Result<T> = std::result::Result<T, SpineError>` defines seven variants:

| Variant | Prefix | Trigger |
| --- | --- | --- |
| `Validation(String)` | `validation error: ...` | Empty strings, `max_sends == 0`, invalid `cost_usd`, negative rollup counts |
| `Conflict(String)` | `conflict: ...` | Duplicate active channel incident, failed state guard, duplicate `client_msg_id` |
| `NotFound(String)` | `not found: ...` | Missing outbox row ID or no open incident for channel |
| `Delivery(String)` | `delivery failed: ...` | Transport failure, body-read error, or non-2xx HTTP status (bot token scrubbed) |
| `Sqlite(rusqlite::Error)` | `storage error: ...` | SQLite constraint or connection failure |
| `Serde(serde_json::Error)` | `serialization error: ...` | JSON encoding or decoding failure |
| `Io(std::io::Error)` | `io error: ...` | Filesystem error |

## Durable alert store (`src/store/`)

`SpineStore::open(path)` and `SpineStore::open_in_memory()` enable `journal_mode = WAL`, `busy_timeout = 5000`, `synchronous = NORMAL`, and `foreign_keys = ON`.

Table `alert_outbox` holds `id TEXT PRIMARY KEY`, `channel_key TEXT NOT NULL`, `incident_id TEXT NOT NULL`, `summary TEXT NOT NULL`, `outbox_state TEXT NOT NULL`, `incident_state TEXT NOT NULL`, `sends INTEGER NOT NULL DEFAULT 0`, `max_sends INTEGER NOT NULL CHECK (max_sends >= 1)`, `owed INTEGER NOT NULL CHECK (owed IN (0, 1))`, `ambiguous INTEGER NOT NULL DEFAULT 0`, `created_at INTEGER NOT NULL`, and `updated_at INTEGER NOT NULL`. Partial unique index `idx_outbox_active_channel` covers `channel_key WHERE incident_state = 'open' OR outbox_state IN ('pending', 'sent', 'arrived', 'stale')`.

Table `delivery_receipts` holds `outbox_id TEXT PRIMARY KEY REFERENCES alert_outbox(id) ON DELETE RESTRICT`, `client_msg_id TEXT NOT NULL UNIQUE`, `remote_msg_id TEXT NOT NULL`, and `recorded_at INTEGER NOT NULL`.

Every `SpineStore` mutation runs inside an `IMMEDIATE` transaction: `open_degraded_incident`, `mark_healthy`, `recover_after_restart`, `begin_send`, `mark_arrived`, `record_receipt`, `mark_send_failed`, and `abandon_pending` (paired with read methods `list_pending` and `list_all`).

## Network delivery (`src/sender.rs`)

`DELIVERY_TIMEOUT` is `5` seconds per attempt. `HttpAlertClient::deliver` formats `client_msg_id` as `"<row.id>:attempt:<row.sends>"`, attaches `Idempotency-Key: <client_msg_id>` plus optional `Authorization: Bearer <token>`, and posts JSON `{ "chat_id", "text", "outbox_id", "incident_id", "channel_key", "client_msg_id" }`. Any `2xx` status extracts `message_id` or `result.message_id` (defaulting to `"ok"`), sets `arrived`, and writes `delivery_receipts` atomically.

## Usage ledger (`src/ledger.rs`)

`UsageLedger::open(path)` and `UsageLedger::open_in_memory()` initialize `STRICT` tables `usage_calls` (`id`, `trace_id`, `agent_id`, `model`, `provider`, `input_tokens >= 0`, `output_tokens >= 0`, nullable `cost_usd REAL`, `created_at`) and `usage_tool_results` (`id`, `call_id` referencing `usage_calls(id) ON DELETE CASCADE`, `trace_id`, `agent_id`, `tool_name`, `ok IN (0, 1)`, `duration_ms >= 0`, `created_at`).

`validate_cost_usd(cost)` rejects `!cost.is_finite() || cost < 0.0` with `SpineError::Validation`. `UsageLedger::record_call` validates finite non-negative `cost_usd` when `Some`, storing `None` as SQL `NULL`. `UsageLedger::rollup` returns `known_cost_usd = COALESCE(SUM(cost_usd), 0.0)` alongside `unknown_cost_calls = SUM(CASE WHEN cost_usd IS NULL THEN 1 ELSE 0 END)`.

## Telemetry (`src/telemetry.rs`)

Attribute constants: `gen_ai.system`, `gen_ai.request.model`, `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `sage.trace_id`, `sage.agent_id`, `sage.turn_id`, `sage.badge.session`, and `sage.outcome`. `build_turn_span` emits `sage.turn` and accepts no secret slice; `build_gen_ai_span` emits `gen_ai.request` and runs `scrub_text` across every attribute field against the supplied `&[&str]` secrets. `scrub_json` walks arrays and object values recursively while preserving object keys.

## Alert state machine (`src/alert_machine.rs`)

`DEFAULT_MAX_SENDS` equals `3`. `IncidentState` serializes in `snake_case` as `open` or `closed`; `OutboxState` serializes as `none`, `pending`, `sent`, `arrived`, `stale`, `delivered`, or `abandoned`.

`AlertChannelModel` fields: `up: bool`, `incident: IncidentState`, `outbox: OutboxState`, `sends: u32`, `max_sends: u32`, `owed: bool`, `told: u32`, `ambiguous: u32`. Calling `AlertChannelModel::new(max)` clamps `max_sends` to `max.max(1)`.

| Event | Precondition | Effect |
| --- | --- | --- |
| `Degraded` | `incident == Closed` and `outbox` in `{None, Delivered, Abandoned}` | `incident = Open`, `outbox = Pending`, `sends = 0`, `owed = true`, `told = 0`, `ambiguous = 0` |
| `Healthy` | `incident == Open` | `incident = Closed` (`outbox`, `owed`, and counters unchanged) |
| `Send` | `up && outbox == Pending && sends < max_sends` | `outbox = Sent`, `sends += 1` |
| `Abandon` | `up && outbox == Pending && sends >= max_sends` | `outbox = Abandoned`, `owed = false` |
| `Arrive` | `up && outbox == Sent` | `outbox = Arrived`, `told += 1` |
| `Receipt` | `up && outbox == Arrived` | `outbox = Delivered`, `owed = false` |
| `Fail` | `up && outbox == Sent` | `outbox = Pending` |
| `Crash` | `up` | `up = false`; `Sent`/`Arrived` transition to `Stale` |
| `Recover` | `!up` | `up = true`; `Stale` transitions to `Pending` with `ambiguous += 1` |

`check_invariants` validates four properties together:

1. `OwedIsDurable`: `owed => outbox` in `{Pending, Sent, Arrived, Stale}`.
2. `AtMostOnceOutsideCrash`: `ambiguous == 0 => told <= 1`.
3. `SendsBounded`: `sends <= max_sends + ambiguous`.
4. `EventuallySettled`: `outbox` in `{Delivered, Abandoned} => !owed`.
