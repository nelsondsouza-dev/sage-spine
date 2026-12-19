# sage-spine Specification (ADR-0051 + ADR-0039)

Shared event spine telemetry constants, crash-safe degraded-turn alert outbox & delivery (`SpineAlert.tla`), and SQLite usage ledger.

## 1. Shared Telemetry & Secret Redaction
- Standard OTel / Sage attribute names:
  - `gen_ai.system`
  - `gen_ai.request.model`
  - `gen_ai.usage.input_tokens`
  - `gen_ai.usage.output_tokens`
  - `sage.trace_id`
  - `sage.agent_id`
  - `sage.turn_id`
  - `sage.badge.session`
  - `sage.outcome`
- Any secret token / bearer credential passed to log/span redaction must never appear in emitted fields or JSON events.

## 2. Degraded-Turn Alert Machine (`SpineAlert.tla` Bidirectional Conformance)
- Incident states: `Open`, `Closed`.
- Outbox states: `None`, `Pending`, `Sent`, `Arrived`, `Stale`, `Delivered`, `Abandoned`. (`Mem` volatile state from broken TLA+ model MUST NEVER exist.)
- Default `MAX_SENDS = 3` (configurable >= 1).
- Transitions:
  - `Degraded`: requires `incident == Closed` and `outbox in {None, Delivered, Abandoned}` -> `incident' = Open`, `outbox' = Pending`, `sends' = 0`, `owed' = true`, resets `told = 0, ambiguous = 0`.
  - `Healthy`: requires `incident == Open` -> `incident' = Closed`, outbox UNCHANGED (`close_clears_outbox` is forbidden!).
  - `Send`: requires `up && outbox == Pending && sends < max_sends` -> `outbox' = Sent`, `sends' = sends + 1`.
  - `Abandon`: requires `up && outbox == Pending && sends >= max_sends` -> `outbox' = Abandoned`, `owed' = false`.
  - `Arrive`: requires `up && outbox == Sent` -> `outbox' = Arrived`, `told' = told + 1`.
  - `Receipt`: requires `up && outbox == Arrived` -> `outbox' = Delivered`, `owed' = false`.
  - `Fail`: requires `up && outbox == Sent` -> `outbox' = Pending`.
  - `Crash`: `up = false`, every `outbox in {Sent, Arrived}` -> `Stale`.
  - `Recover`: `up = true`, every `outbox == Stale` -> `Pending` (`ambiguous' = ambiguous + 1`; never resends `Delivered`).
- Safety & Liveness Invariants (verified exhaustively in bounded BFS test):
  1. `OwedIsDurable`: `owed => outbox in {Pending, Sent, Arrived, Stale}`.
  2. `AtMostOnceOutsideCrash`: `ambiguous == 0 => told <= 1`.
  3. `SendsBounded`: `sends <= max_sends + ambiguous`.
  4. `EventuallySettled`: terminal/settled `(delivered | abandoned)` implies `!owed`.

## 3. Crash-Safe Alert Store & Delivery Sender
- SQLite WAL schema: `incidents`, `alert_outbox`, `delivery_receipts`.
- Opening or recovering the store sweeps `Sent` and `Arrived` outbox rows back to `Pending` via `Stale` (`ambiguous_count += 1`), never touching `Delivered` or `Abandoned`.
- Transport sends to a configurable endpoint (loopback or Telegram `sendMessage`-compatible URL) with `client_msg_id` / `idempotency_key`; HTTP 2xx writes `delivery_receipts` and moves row to `Delivered` in one transaction; 5xx or transport failure moves `Sent -> Pending` for bounded retry until `max_sends` -> `Abandoned`.

## 4. Usage Ledger (ADR-0039 Nullable Unknown Cost)
- SQLite tables: `usage_calls` (`id`, `trace_id`, `agent_id`, `model`, `provider`, `input_tokens`, `output_tokens`, `cost_usd` nullable REAL, `created_at`) and `usage_tool_results` (`id`, `call_id`, `trace_id`, `agent_id`, `tool_name`, `ok`, `duration_ms`, `created_at`).
- Unknown cost MUST be stored as SQL `NULL` (`cost_usd: None`), NEVER coerced to `0.0`.
- Rollups report both known cost sum (`SUM(cost_usd)`) AND count of calls with unknown cost (`unknown_cost_calls`).
