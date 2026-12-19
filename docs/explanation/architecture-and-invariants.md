# Explanation: architecture and invariants

## What sage-spine is for

Agent runs need three things that are easy to lose in logs: a durable record of
what each model call cost, a guaranteed way to tell a human that a turn
degraded, and telemetry that can be joined across systems without leaking
secrets. `sage-spine` provides those three seams in one small Rust crate: a
nullable-cost usage ledger (ADR-0039), a crash-safe degraded-turn alert outbox
(ADR-0051, `SpineAlert.tla`), and shared OTel/Sage attribute names with secret
redaction.

It deliberately does **not** run an agent loop, an exporter, or a scheduler.
Hosts call the library or the `spine` CLI and own retry timing, endpoint
selection, and span export.

## Module architecture

| Module | Responsibility |
| --- | --- |
| `telemetry` | Attribute constants, `SpanEvent`, span builders, `scrub_text` / `scrub_json` redaction |
| `alert_machine` | In-memory `AlertChannelModel`: incident/outbox states, the nine `AlertEvent`s, `step`/`can_step`, and the four invariants |
| `store` | Durable `SpineStore`: SQLite WAL `alert_outbox` + `delivery_receipts`, guarded transitions, recovery sweep |
| `sender` | `HttpAlertClient` (Telegram-compatible POST, 5 s timeout, per-attempt idempotency key) and `flush_pending` |
| `ledger` | `UsageLedger`: `usage_calls` + `usage_tool_results` (`STRICT`), nullable cost, rollups |
| `cli` | Clap `spine` binary: JSON in/out, `SAGE_SPINE_DB`, subcommands |
| `error` | `SpineError` (`thiserror`) and the `Result<T>` alias |

Both durable stores open the same kind of file (WAL, 5 s busy timeout,
`synchronous = NORMAL`, foreign keys on) but maintain separate schemas and
separate connections. The CLI opens whichever store a subcommand needs against
the same `--db` path.

## Two state machines, one protocol

`SpineAlert.tla` describes one channel as a single state: an incident flag, an
outbox state, send counters, an `owed` flag, a `told` counter, and an
`ambiguous` counter. The Rust `AlertChannelModel` mirrors it directly so the
bounded BFS test can exhaustively verify the invariants for `max_sends` 2 and
3 (depth 40, asserting `Delivered`, `Abandoned`, `Stale`, and `ambiguous > 0`
are all reachable).

The durable store keeps the same protocol but one **row per incident** instead
of one mutable channel record. `Degraded` becomes an insert of a fresh
`pending`/`open`/`owed` row (new UUIDv7 `id` and `incident_id`); `Healthy`
becomes an update of `incident_state` only; `Send`/`Arrive`/`Receipt`/`Fail`/
`Abandon` become guarded single-row updates; `Crash`+`Recover` collapse into
`recover_after_restart`. History is preserved: closing and reopening a channel
appends a new row rather than recycling the old one, and the TLA's "settled"
precondition is enforced by refusing a new incident while an active row exists
for the channel (application pre-check plus a partial unique index).

### Events

| TLA event | Model effect | Durable equivalent |
| --- | --- | --- |
| Degraded | Open incident, queue pending alert, reset counters | `open_degraded_incident` (insert) |
| Healthy | Close incident, outbox untouched | `mark_healthy` (incident column only) |
| Send | Pending → Sent when up and budget remains | `begin_send` |
| Arrive | Sent → Arrived, `told += 1` | `mark_arrived` |
| Receipt | Arrived → Delivered, `owed = false` | `record_receipt` (+ receipt row, same transaction) |
| Fail | Sent → Pending | `mark_send_failed` |
| Abandon | Pending → Abandoned at budget exhaustion | `abandon_pending` |
| Crash / Recover | Sent/Arrived → Stale → Pending, `ambiguous += 1` | `recover_after_restart`: Sent/Arrived → Pending, `ambiguous += 1` |

The store never writes the `stale` state; `stale` exists in the enum, the
model, and the table `CHECK`, but recovery compresses Crash+Recover into a
single sweep. See the discrepancies section.

## The four invariants, and why they matter

1. **`OwedIsDurable`** — `owed ⇒ outbox ∈ {Pending, Sent, Arrived, Stale}`.
   An alert the system believes it owes must always have a durable home.
   `Degraded` sets `owed` together with `Pending`; only `Receipt` (Delivered)
   and `Abandon` (Abandoned) clear it, each paired with the settled state.
2. **`AtMostOnceOutsideCrash`** — `ambiguous == 0 ⇒ told <= 1`. Without a
   crash window, the human is told at most once. A crash during `Sent`/
   `Arrived` makes the outcome unknowable — the message may have arrived —
   so `Recover` pays for a resend with `ambiguous += 1` and the guarantee is
   honestly relaxed from that point.
3. **`SendsBounded`** — `sends <= max_sends + ambiguous`. Every crash recovery
   can cost at most one extra send beyond the budget; normal retries never
   exceed `max_sends` (default 3). The store enforces the same bound with
   `sends < max_sends` on `begin_send` and `sends >= max_sends` on
   `abandon_pending`.
4. **`EventuallySettled`** — a `Delivered`/`Abandoned` outbox is never still
   owed. Settlement and clearing `owed` happen in the same guarded update.

Two design rules fall out of these invariants:

- **Closing an incident never cancels an alert.** `Healthy` touches only
  `incident_state`. A service that flaps healthy→degraded quickly still owes
  the operator the degraded notification; silently dropping it would break
  `OwedIsDurable`. The channel also stays blocked for new incidents while the
  alert is unsettled, even if the incident is closed.
- **A delivered alert is never resent.** `recover_after_restart` and `flush_
  pending` only look at `sent`/`arrived` and `pending` rows respectively.
  Resending a settled row would violate at-most-once outside a crash window.
  The receipt row (written in the same transaction as `Delivered`) is the
  durable proof that settlement was real, and its `client_msg_id` is `UNIQUE`.

## Delivery and idempotency

The sender identifies each HTTP attempt as `"<outbox_id>:attempt:<sends>"`,
where `sends` is the already-incremented counter from `begin_send`. The value
is sent three ways at once: the JSON `client_msg_id` field, the
`Idempotency-Key` header, and the `delivery_receipts.client_msg_id` column.
Each *attempt* gets a fresh key, so a retry after a crash is a new attempt
with a new key — the endpoint cannot dedupe an ambiguous resend; the
`ambiguous` counter and the operator's tolerance for a duplicate are the
mitigation, exactly as the TLA model accounts for it.

Only HTTP 2xx settles a row. On success the sender extracts a remote message
id (`message_id`, else `result.message_id`, else `"ok"`), marks `arrived`,
and then records the receipt — the `Arrived → Delivered` update and the
receipt insert commit or roll back together, so a delivered row always has
exactly one receipt and a receipt never exists for an unsettled row. On any
failure the row returns to `pending`; `flush_pending` then either retries it on
a later call or abandons it once `sends >= max_sends`. Delivery errors are
scrubbed of the bot token before they can surface in logs or spans.

## Why unknown cost is NULL

ADR-0039: if a provider does not report the cost of a call, the ledger stores
SQL `NULL`. Coercing unknown to `0.0` would silently understate spend and make
a free call indistinguishable from an unpriced one. Rollups therefore report
two numbers side by side: `known_cost_usd = SUM(cost_usd)` over calls with a
known cost, and `unknown_cost_calls`, the count where cost is `NULL`. A real
zero cost (`Some(0.0)`) is stored as `0.0` and does not increment the unknown
count. The `STRICT` tables, `CHECK (input_tokens >= 0)`, and the tool-result
foreign key keep the ledger honest at the storage layer.

## Redaction

Telemetry strings frequently contain URLs with bot tokens and bearer headers.
`scrub_text` replaces every occurrence of each non-empty secret with
`[REDACTED]`; `scrub_json` applies it recursively to string values (object keys
are left intact). `build_gen_ai_span` scrubs all string attributes, and the
sender scrubs the bot token out of delivery errors. The known gap is
`build_turn_span`, which takes no secrets and cannot scrub — callers must not
feed it secret-bearing strings.

## Observed discrepancies: SPEC.md vs code

These are factual differences a reader should know; the code behavior above is
what runs today.

1. **`incidents` table.** `SPEC.md` (§3) lists tables `incidents`,
   `alert_outbox`, `delivery_receipts`. The code creates only `alert_outbox`
   and `delivery_receipts` (plus the partial unique index); incident state is
   the `incident_state` column on `alert_outbox`.
2. **Recovery on open.** `SPEC.md` (§3) says opening or recovering sweeps
   `Sent`/`Arrived` back via `Stale`. The code does not sweep on open:
   `SpineStore::open` only initializes pragmas and schema. The sweep is the
   explicit `recover_after_restart` call (CLI `alert-recover`), it goes
   directly to `pending` (no persisted `stale` row), and the end-to-end tests
   model a crash by reopening the store and then calling recovery.
3. **`max_sends = 0` handling.** `AlertChannelModel::new(0)` clamps to `1`;
   `SpineStore::open_degraded_incident(..., 0, ...)` and therefore
   `spine alert-open --max-sends 0` return a validation error.
4. **Per-row delivery errors.** `flush_pending` discards the `Delivery` error
   per row (`Err(_) → mark_send_failed`) and reports only the delivered count;
   failures are observable by re-listing rows, not from the flush output.

## Open questions

These are decisions the current code leaves open; they are recorded here rather
than resolved by documentation fiat:

- Should `SpineStore::open` auto-recover `sent`/`arrived` rows (per the
  `SPEC.md` wording), or is explicit `alert-recover` the intended contract?
- Should recovery persist the `stale` state to mirror `Crash` exactly, or is
  the compressed `sent/arrived → pending` sweep sufficient?
- Should `build_turn_span` gain the same secret-scrubbing parameters as
  `build_gen_ai_span`?
- Should `flush_pending` surface per-row delivery failures instead of only a
  count?
- Should the CLI expose `record_tool_result`, which is currently library-only?
- There is no schema version/migration framework (`CREATE TABLE IF NOT
  EXISTS` only); what is the upgrade path when columns change?
