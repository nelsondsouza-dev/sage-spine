# sage-spine — Knowledge Map

This map reorganizes repository understanding into four reusable views:
factual, procedural, conceptual, and open-question knowledge. Claims are
grounded in `Cargo.toml`, `SPEC.md`, `src/**/*.rs`, and `tests/e2e_spine.rs`.

## Contents

- [View 1 — Factual](#view-1--factual)
- [View 2 — Procedural](#view-2--procedural)
- [View 3 — Conceptual](#view-3--conceptual)
- [View 4 — Questions](#view-4--questions)

## View 1 — Factual

### Identity and entry points

| Fact | Evidence |
| --- | --- |
| Package `sage-spine` 0.1.0, edition 2021, license `Apache-2.0` (`NOTICE` attribution) | `Cargo.toml`, `LICENSE`, `NOTICE` |
| Library `sage_spine` (`src/lib.rs`); binary `spine` (`src/bin/spine.rs`) | `Cargo.toml`, `src/lib.rs` |
| Description: event spine telemetry, crash-safe degraded-turn alert outbox (ADR-0051), nullable usage ledger (ADR-0039) | `Cargo.toml`, `SPEC.md` |
| Policy: `#![forbid(unsafe_code)]`, `#![deny(clippy::unwrap_used)]`; clippy `all = warn`, `unwrap_used = deny` | `src/lib.rs`, `Cargo.toml` |
| Re-exports are only `Result`, `SpineError`, `UsageLedger`, `SpineStore` | `src/lib.rs` |

### Telemetry facts

| Fact | Evidence |
| --- | --- |
| Nine attribute constants: `gen_ai.system`, `gen_ai.request.model`, `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `sage.trace_id`, `sage.agent_id`, `sage.turn_id`, `sage.badge.session`, `sage.outcome` | `src/telemetry.rs` |
| `SpanEvent { name, at, attrs }`; `attrs` is `BTreeMap<String, String>` | `src/telemetry.rs` |
| `build_turn_span` → `sage.turn`, 4 attrs (5 with badge), no scrubbing | `src/telemetry.rs` |
| `build_gen_ai_span` → `gen_ai.request`, 8 attrs (9 with badge), all string attrs scrubbed | `src/telemetry.rs` |
| `scrub_text` replaces each non-empty secret with `[REDACTED]`; `scrub_json` recurses values, keys intact | `src/telemetry.rs` |
| No secret supplied to a scrubbing helper appears in emitted fields; token counts are never scrubbed | `src/telemetry.rs` |

### Alert machine facts

| Fact | Evidence |
| --- | --- |
| `DEFAULT_MAX_SENDS = 3`; `AlertChannelModel::new` clamps `max_sends` to `>= 1` | `src/alert_machine.rs` |
| Incident states: `Open`/`Closed` (`open`/`closed`). Outbox states: `None`, `Pending`, `Sent`, `Arrived`, `Stale`, `Delivered`, `Abandoned` | `src/alert_machine.rs` |
| There is no `Mem` state anywhere in the enum | `src/alert_machine.rs` |
| Nine events in source order: `Degraded`, `Healthy`, `Send`, `Abandon`, `Arrive`, `Receipt`, `Fail`, `Crash`, `Recover` | `src/alert_machine.rs::AlertEvent::ALL` |
| `Healthy` closes the incident and never touches outbox or `owed` | `src/alert_machine.rs::step` |
| `Fail` returns `Sent` to `Pending`; `Crash` maps `Sent`/`Arrived` to `Stale`; `Recover` maps `Stale` to `Pending` with `ambiguous += 1` | `src/alert_machine.rs::step` |
| Invariants: `OwedIsDurable`, `AtMostOnceOutsideCrash`, `SendsBounded`, `EventuallySettled` | `src/alert_machine.rs::check_invariants` |
| Bounded BFS covers `max_sends` 2 and 3, depth 40, and reaches `Delivered`, `Abandoned`, `Stale`, `ambiguous > 0` | `src/alert_machine.rs` tests |

### Store and delivery facts

| Fact | Evidence |
| --- | --- |
| Tables created by `SpineStore`: `alert_outbox`, `delivery_receipts`, partial unique index `idx_outbox_active_channel`; no `incidents` table | `src/store.rs::SCHEMA_SQL` |
| `AlertOutboxRow`: `id`, `channel_key`, `incident_id`, `summary`, `outbox_state`, `incident_state`, `sends`, `max_sends`, `owed`, `ambiguous`, `created_at`, `updated_at` | `src/store.rs` |
| `DeliveryReceipt`: `outbox_id`, `client_msg_id`, `remote_msg_id`, `recorded_at` | `src/store.rs` |
| Opening does not recover; only `recover_after_restart` sweeps `sent`/`arrived` to `pending` with `ambiguous += 1`, never touching `delivered`/`abandoned` | `src/store.rs` |
| `record_receipt` transitions `arrived -> delivered` (`owed = 0`) and inserts the receipt in one transaction; duplicate `client_msg_id` rolls both back | `src/store.rs::record_receipt` |
| Delivery timeout is 5 seconds; payload is `{chat_id, text, outbox_id, incident_id, channel_key, client_msg_id}`; header `Idempotency-Key` equals `client_msg_id` | `src/sender.rs` |
| `client_msg_id = "<outbox_id>:attempt:<sends>"`, unique per attempt | `src/sender.rs::client_msg_id` |
| Remote id order: `/message_id`, else `/result/message_id`, else `"ok"` | `src/sender.rs::remote_msg_id_from_body` |
| `flush_pending` abandons exhausted rows without HTTP, returns the count of delivered rows, and discards per-row delivery errors | `src/sender.rs::flush_pending` |
| Delivery error text is scrubbed of the bot token when the token is non-empty | `src/sender.rs::delivery_error` |

### Ledger and CLI facts

| Fact | Evidence |
| --- | --- |
| `usage_calls` is `STRICT` with nullable `cost_usd REAL`; unknown cost is SQL `NULL`, never `0.0` | `src/ledger.rs::SCHEMA`, `SPEC.md` §4 |
| `usage_tool_results` references `usage_calls(id)` with `ON DELETE CASCADE`; unknown `call_id` fails | `src/ledger.rs` |
| `UsageRollup`: `total_calls`, `total_input_tokens`, `total_output_tokens`, `known_cost_usd`, `unknown_cost_calls`, `total_tool_results`, `failed_tool_results` | `src/ledger.rs` |
| CLI set is exactly eight subcommands: `alert-open`, `alert-healthy`, `alert-recover`, `alert-flush`, `alert-list`, `ledger-record-call`, `ledger-rollup`, `ledger-list`; no tool-result command | `src/cli.rs` |
| Global `--db` (env `SAGE_SPINE_DB`), default `~/.sage/spine/spine.db`; `--max-sends` default 3; `--limit` default 50 | `src/cli.rs` |
| `ledger-record-call` generates UUIDv7 `id` and wall-clock `created_at`; every command prints one JSON line; errors exit 1 | `src/cli.rs`, `src/bin/spine.rs` |
| E2E tests use a loopback Axum stand-in on `127.0.0.1:0` and cover happy path, healthy-never-clears, 500 retry, exhaustion/abandon, crash recovery from `sent`/`arrived`, and NULL-cost + redaction | `tests/e2e_spine.rs` |
| `tracing` is a declared dependency with no `tracing::` call in `src/` | `Cargo.toml`; `src/**/*.rs` |

## View 2 — Procedural

| Procedure | Steps / inputs | Output |
| --- | --- | --- |
| Open a database | `SpineStore::open` or `UsageLedger::open` sets WAL, busy timeout 5000 ms, `synchronous = NORMAL`, `foreign_keys = ON`, then `CREATE TABLE IF NOT EXISTS`. CLI creates the parent directory first. | A ready store; opening never recovers alert rows. |
| Raise a degraded incident | `alert-open --channel C --summary S [--max-sends N]` (validate non-empty, `N >= 1`, no active row for `C`). | JSON `AlertOutboxRow` in `pending`/`open`/`owed`. A duplicate active channel is `Conflict`. |
| Close a healthy incident | `alert-healthy --channel C`. Updates only `incident_state`; outbox and `owed` unchanged. | `{"channel":C,"status":"healthy"}` or `NotFound`. Alert remains deliverable. |
| Recover after a crash | Run `alert-recover` (or `recover_after_restart`) after restart, before flushing. `sent`/`arrived -> pending`, `ambiguous += 1`. | `{"recovered": n}`; settled rows untouched; safe to repeat. |
| Flush alerts | `alert-flush --endpoint URL --chat-id ID [--bot-token T]`: snapshot pending rows, abandon exhausted rows, `begin_send`, POST, then `mark_arrived` + `record_receipt` (2xx) or `mark_send_failed` (failure). 5 s timeout per attempt. | `{"delivered": n}`; failed rows return to `pending`. Use a loopback endpoint for local testing. |
| Record a call | `ledger-record-call` with trace/agent/model/provider/tokens and optional `--cost-usd`; or `UsageLedger::record_call`. Omit cost for unknown. | Stored `UsageCall` JSON; `cost_usd: null` when unknown. |
| Record a tool result | Library only: `record_tool_result` with the parent `call_id`. Missing call fails the FK. | A `usage_tool_results` row counted by rollups. |
| Roll up usage | `ledger-rollup [--agent-id A]`; read `known_cost_usd` beside `unknown_cost_calls`. `ledger-list` for the rows, newest first. | One `UsageRollup` object or `UsageCall[]`. |
| Emit telemetry | `build_turn_span` for `sage.*` turns (no scrubbing) or `build_gen_ai_span` with `secrets` for model calls (all strings scrubbed); `scrub_json` for nested events. | A `SpanEvent`/JSON value for the host exporter. |
| Verify invariants (library) | Construct `AlertChannelModel`, apply `AlertEvent`s with `step`, check `can_step` and `check_invariants`; BFS tests explore all reachable states for `max_sends` 2 and 3. | Invariant verdict or all violations joined in one `Validation` error. |
| Settle a channel for reuse | Deliver (`delivered`, no longer owed) or abandon exhausted rows, then `alert-healthy`, then `alert-open` for a fresh incident with reset counters and new ids. | A new `pending` row; old rows remain as history. |

## View 3 — Conceptual

### Concept diagram

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Berkeley Mono, JetBrains Mono, IBM Plex Mono, ui-monospace, Consolas, monospace", "primaryColor": "#fafaf7", "primaryTextColor": "#1a1a1a", "primaryBorderColor": "#1a1a1a", "lineColor": "#3a3a3a", "secondaryColor": "#efefe7", "tertiaryColor": "#e2e2da"}}}%%
flowchart LR
    TELEMETRY["telemetry attributes + redaction"] --> LEDGER["usage ledger"]
    LEDGER --> NULLCOST["nullable unknown cost"]
    INCIDENT["degraded incident"] --> OUTBOX["durable alert outbox"]
    OUTBOX --> BOUND["bounded sends"]
    BOUND --> RECEIPT["atomic receipt"]
    OUTBOX --> CRASH["crash ambiguity"]
    MACHINE["SpineAlert invariants"] --> OUTBOX
    MACHINE --> BOUND
```

### Core concepts

| Concept | Mental model | Main elements |
| --- | --- | --- |
| Owed is durable | Once an incident opens, the alert is owed until a receipt or abandonment settles it. Healthy closes the incident, never the obligation. | `owed`, `pending`/`sent`/`arrived`/`stale`, `OwedIsDurable` |
| Settled is final | `delivered`/`abandoned` clear `owed` in the same update that settles the row and are never resent. | `EventuallySettled`, `delivery_receipts`, `ON DELETE RESTRICT` |
| Ambiguity is priced in | A crash mid-send means the message may have arrived; recovery pays exactly one extra send per interruption and records it. | `ambiguous`, `SendsBounded`, `delivered`-never-resent |
| Bounded attempts | `max_sends` (default 3) caps normal retries; exhaustion leads to `abandoned`, not an infinite loop. | `begin_send`, `abandon_pending`, 5 s timeout |
| Idempotency per attempt | Each attempt carries `<outbox>:attempt:<n>` as body field, header, and receipt key; duplicates are bounded and receipt-backed. | `client_msg_id`, `Idempotency-Key`, `UNIQUE` receipt |
| Unknown ≠ zero | SQL `NULL` cost means "not reported"; rollups expose known sum and unknown count together. | `cost_usd: Option<f64>`, `unknown_cost_calls` |
| Redaction by construction | Secrets are scrubbed before emission on paths that accept them; paths without a secrets parameter must never receive secrets. | `scrub_text`, `scrub_json`, `build_gen_ai_span` vs `build_turn_span` |
| One row per incident | The store appends a new row per incident instead of recycling a channel record; history is the audit trail. | UUIDv7 `id`/`incident_id`, partial unique index |

### Invariants

1. `OwedIsDurable`: `owed ⇒ outbox ∈ {Pending, Sent, Arrived, Stale}`.
2. `AtMostOnceOutsideCrash`: `ambiguous == 0 ⇒ told <= 1`.
3. `SendsBounded`: `sends <= max_sends + ambiguous`.
4. `EventuallySettled`: `outbox ∈ {Delivered, Abandoned} ⇒ !owed`.
5. One active row per channel (application check plus partial unique index).
6. `Delivered` has exactly one receipt row; a duplicate `client_msg_id`
   rolls the whole settlement back.
7. Unknown cost is `NULL`; a recorded `0.0` never increments
   `unknown_cost_calls`.

## View 4 — Questions

### Answered by the code

| Question | Answer | Evidence |
| --- | --- | --- |
| Does a healthy turn clear a pending alert? | No. Only the incident closes; the outbox stays `pending` and owed, and delivery still succeeds later. | `store.rs::mark_healthy`; e2e `healthy_turn_never_clears_pending_outbox` |
| What happens after HTTP 500s? | Each failed flush returns the row to `pending` with `sends` incremented; within budget a later 200 settles it. | `sender.rs::flush_pending`; e2e `http_500_retries_then_succeeds_within_bound` |
| What settles an exhausted alert? | The next flush abandons it without HTTP once `sends >= max_sends`; `owed` clears and a fresh incident becomes possible after healthy. | `flush_pending`; e2e `exhausted_retries_abandon_…` |
| What does crash recovery do to `sent`? | Explicit recovery returns it to `pending` with `ambiguous += 1` and `owed` intact; reopen alone does not. | `recover_after_restart`; e2e `crash_in_sent_or_arrived_recovers_after_reopen` |
| Is unknown cost stored as zero? | No — SQL `NULL`, with `unknown_cost_calls` counting it; a real `--cost-usd 0` stays known. | `ledger.rs` tests; e2e `usage_ledger_preserves_null_unknown_cost_…` |
| Is the bot token added to the endpoint URL? | No. `--endpoint` is used verbatim; the token goes in the bearer header. Pass it as `--bot-token` so errors are scrubbed. | `sender.rs::deliver` |
| What ids does the CLI mint? | UUIDv7 for outbox id, incident id, and ledger call id; timestamps are caller/CLI millisecond values. | `store.rs`, `cli.rs` |

### Open questions

| Question | Why it matters | Current state |
| --- | --- | --- |
| Should opening the store auto-recover `sent`/`arrived`? | `SPEC.md` says opening or recovering sweeps; the code only sweeps on explicit recovery, so a restarted process that flushes without recovering silently skips interrupted rows. | Unresolved; recovery is an explicit operator step in tests and CLI. |
| Should the store persist `stale`? | The TLA model has a `Stale` state; the durable store compresses Crash+Recover into one update. | Unresolved; `stale` exists in the enum/CHECK but is never written. |
| Should there be an `incidents` table? | `SPEC.md` §3 lists one; the code folds incident state into `alert_outbox`. | Unresolved; one row per incident today. |
| Should `build_turn_span` scrub secrets? | It accepts no secrets argument, unlike `build_gen_ai_span`. | Unresolved; callers must keep secrets out of turn spans. |
| Should `flush_pending` report per-row failures? | Delivery errors are discarded; only a delivered count is returned. | Unresolved; operators infer state from `alert-list`. |
| Should any 2xx body count as success? | The sender accepts every 2xx and falls back to remote id `"ok"`, even for `{"ok":false}` bodies. | Unresolved; Telegram-compatible 2xx is assumed well-formed. |
| Should the CLI record tool results? | The library supports them; the CLI does not. | Unresolved. |
| What is the schema migration path? | Only `CREATE TABLE IF NOT EXISTS`; no versioning. | Unresolved. |
| Should alert summaries be scrubbed before sending? | The summary is delivered verbatim as message text. | Unresolved; callers must keep secrets out of summaries. |
