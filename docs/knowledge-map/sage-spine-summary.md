# sage-spine — End-to-End Summary

## Scope

- Repository: `sage-spine`, inspected at `main` / `bc3345c`
  (`SPINE-WAVE2: Implement alert delivery client, CLI, and E2E verification`),
  with a clean working tree at inspection time. The implementation builds on
  the two preceding ADR-0051 commits.
- Boundary: the `sage-spine` crate (`sage_spine` library plus the `spine`
  binary), its SQLite schemas, the `SpineAlert.tla`-conformant state machine,
  the HTTP alert sender, the nullable-cost usage ledger, and the in-tree
  end-to-end tests. Host agent loops, Telegram itself, span exporters, and
  scheduling are outside this repository.
- Document type: implementation-as-built, derived from `Cargo.toml`,
  `SPEC.md`, `src/**/*.rs`, and `tests/e2e_spine.rs`. It is not a target-state
  design. Where the specification and code differ, both are stated.

## Executive Summary

`sage-spine` is the shared event spine for Sage agent runs. It is a small Rust
crate with four collaborating modules over SQLite: shared telemetry attributes
and redaction, a crash-safe degraded-turn alert outbox, an idempotent HTTP
delivery sender, and a nullable-cost usage ledger. A Clap-based `spine` CLI
exposes the alert and ledger operations as JSON commands. There is no server
and no background scheduler; a host process or operator drives the library or
CLI.

The alert design is the core of ADR-0051. One channel has an incident state
(`open`/`closed`) and an outbox state (`none`, `pending`, `sent`, `arrived`,
`stale`, `delivered`, `abandoned`). A degraded turn opens an incident and
queues an owed alert; a healthy turn may close the incident but never clears
the owed alert. Each HTTP attempt is bounded by `max_sends` (default 3), gets a
stable per-attempt idempotency key (`<outbox_id>:attempt:<sends>`), and settles
to `delivered` only when a 2xx response and a durable receipt are recorded in
one transaction. A crash during `sent`/`arrived` is recovered explicitly:
those rows return to `pending` and increment `ambiguous`, acknowledging that
the message may have arrived and may be duplicated. Exhausted rows are
`abandoned`. The four `SpineAlert.tla` invariants are checked in memory and
exercised by bounded breadth-first search in tests.

The ledger is the other durable seam. `usage_calls` stores trace id, agent id,
model, provider, token counts, a nullable `cost_usd`, and a timestamp;
`usage_tool_results` stores per-tool outcomes linked by foreign key. Unknown
cost is SQL `NULL`, never coerced to `0.0`; rollups report the known cost sum
and the count of unknown-cost calls so spend is never silently understated.
Both stores use WAL, a 5-second busy timeout, `synchronous = NORMAL`, and
foreign keys.

Telemetry exposes the exact OTel/Sage attribute names and two span builders.
`build_gen_ai_span` scrubs every string attribute against caller-supplied
secrets; `scrub_text` and `scrub_json` are reusable. The sender scrubs the bot
token out of delivery errors. The main operational caveats are observed rather
than implied: opening the store does not auto-recover interrupted rows, the
`incidents` table named in `SPEC.md` does not exist, per-row delivery failures
are not printed by `flush_pending`, and `build_turn_span` has no scrubbing
parameters.

## Repository Map

### Runtime and durable state

| Area | Files | Role |
| --- | --- | --- |
| Alert state machine | `src/alert_machine.rs` | `IncidentState`, `OutboxState`, `AlertEvent`, `AlertChannelModel`, `step`, `can_step`, `check_invariants`, bounded BFS tests |
| Alert store | `src/store.rs` | `SpineStore`, `AlertOutboxRow`, `DeliveryReceipt`, WAL schema, guarded transitions, recovery sweep |
| Delivery sender | `src/sender.rs` | `DeliveryTarget`, `HttpAlertClient`, `deliver`, `client_msg_id`, `flush_pending` |
| Usage ledger | `src/ledger.rs` | `UsageLedger`, `UsageCall`, `UsageToolResult`, `UsageRollup`, `STRICT` schemas, rollups |
| Telemetry | `src/telemetry.rs` | Attribute constants, `SpanEvent`, span builders, `scrub_text`, `scrub_json` |
| CLI | `src/cli.rs`, `src/bin/spine.rs` | Clap parsing, JSON output, store/ledger orchestration, exit codes |
| Errors and exports | `src/error.rs`, `src/lib.rs` | `SpineError`, `Result`, module and re-export surface |

### Supporting surfaces

| Area | Files | Role |
| --- | --- | --- |
| Specification | `SPEC.md` | ADR-0051 + ADR-0039 requirements, transitions, invariants, schemas |
| Crate policy | `Cargo.toml` | Dependencies, `unsafe_code = forbid`, `clippy::unwrap_used = deny` |
| End-to-end tests | `tests/e2e_spine.rs` | Loopback Axum Telegram stand-in; delivery, retry, exhaustion, crash recovery, ledger, redaction |
| Inline tests | `src/**/*.rs` (`#[cfg(test)]`) | Transition matrix, BFS, store guards, CLI parsing, ledger, telemetry |
| Documentation | `README.md`, `docs/**` | This summary, four-view map, Diátaxis pages |

## Runtime Architecture

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Berkeley Mono, JetBrains Mono, IBM Plex Mono, ui-monospace, Consolas, monospace", "primaryColor": "#fafaf7", "primaryTextColor": "#1a1a1a", "primaryBorderColor": "#1a1a1a", "lineColor": "#3a3a3a", "secondaryColor": "#efefe7", "tertiaryColor": "#e2e2da", "clusterBkg": "#f4f4ee", "clusterBorder": "#8a8a82"}}}%%
flowchart TD
    CLI["spine CLI"] --> STORE["SpineStore"]
    CLI --> LEDGER["UsageLedger"]
    CLI --> SENDER["flush_pending"]
    LIB["library callers"] --> STORE
    LIB --> LEDGER
    LIB --> TELEM["telemetry builders"]
    STORE --> MACHINE["SpineAlert state machine"]
    STORE --> DB[("SQLite WAL")]
    LEDGER --> DB
    SENDER --> STORE
    SENDER --> HTTP["HTTP Telegram-compatible endpoint"]
```

The critical boundary is that the state machine is pure and in-memory while
`SpineStore` is the durable projection of the same protocol. `flush_pending`
never mutates the machine directly; it calls guarded store methods. `UsageLedger`
shares the database file but not the tables or connection. Telemetry builders
are side-effect free and return values for the host to export.

## End-To-End Flows

### Degraded alert delivery

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Berkeley Mono, JetBrains Mono, IBM Plex Mono, ui-monospace, Consolas, monospace", "primaryColor": "#fafaf7", "primaryTextColor": "#1a1a1a", "primaryBorderColor": "#1a1a1a", "lineColor": "#3a3a3a", "secondaryColor": "#efefe7", "tertiaryColor": "#e2e2da"}}}%%
sequenceDiagram
    participant Op as Operator or host
    participant S as SpineStore
    participant F as flush_pending
    participant H as HTTP endpoint
    participant DB as SQLite

    Op->>S: open_degraded_incident(channel, summary, max_sends)
    S->>DB: INSERT pending / open / owed=1
    Op->>F: alert-flush --endpoint --chat-id
    F->>S: list_pending()
    S->>DB: SELECT pending rows
    F->>S: begin_send(id)
    S->>DB: UPDATE sent, sends += 1
    F->>H: POST summary + client_msg_id
    alt HTTP 2xx
        H-->>F: message_id or ok
        F->>S: mark_arrived(id)
        F->>S: record_receipt(id, client_msg_id, remote_msg_id)
        S->>DB: delivered + receipt in one transaction
    else non-2xx or transport failure
        H-->>F: error
        F->>S: mark_send_failed(id)
        S->>DB: pending, still owed
    end
```

### Crash recovery

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Berkeley Mono, JetBrains Mono, IBM Plex Mono, ui-monospace, Consolas, monospace", "primaryColor": "#fafaf7", "primaryTextColor": "#1a1a1a", "primaryBorderColor": "#1a1a1a", "lineColor": "#3a3a3a", "secondaryColor": "#efefe7", "tertiaryColor": "#e2e2da"}}}%%
sequenceDiagram
    participant P as Process
    participant S as SpineStore
    participant DB as SQLite

    P->>S: begin_send(id)
    S->>DB: sent
    P->>S: mark_arrived(id)
    S->>DB: arrived
    Note over P,DB: crash before receipt
    P->>S: open(path) then recover_after_restart(now)
    S->>DB: sent or arrived to pending, ambiguous += 1
    Note over S: delivered and abandoned never touched
    P->>S: flush_pending()
    S->>DB: resend within the bounded budget
```

### Ledger and telemetry

```mermaid
%%{init: {"theme": "base", "themeVariables": {"fontFamily": "Berkeley Mono, JetBrains Mono, IBM Plex Mono, ui-monospace, Consolas, monospace", "primaryColor": "#fafaf7", "primaryTextColor": "#1a1a1a", "primaryBorderColor": "#1a1a1a", "lineColor": "#3a3a3a", "secondaryColor": "#efefe7", "tertiaryColor": "#e2e2da"}}}%%
flowchart LR
    CALL["model call"] --> TELEM["build_gen_ai_span plus scrub"]
    CALL --> LEDGER["UsageLedger.record_call"]
    LEDGER --> CALLS[("usage_calls")]
    TOOL["tool result"] --> RESULTS[("usage_tool_results")]
    CALLS --> ROLLUP["UsageRollup"]
    RESULTS --> ROLLUP
    TELEM --> SINK["emitted span or JSON event"]
```

## Primary Runtime Behavior

### Bootstrap and storage

- `SpineStore::open` and `UsageLedger::open` create a connection, set
  `busy_timeout = 5000`, `journal_mode = WAL`, `synchronous = NORMAL`, and
  `foreign_keys = ON`, then run `CREATE TABLE IF NOT EXISTS` schema SQL.
- The alert store applies pragmas strictly; the ledger treats the WAL pragma
  as best-effort and propagates the rest.
- There is no schema version or migration framework. Both stores create their
  own tables and can coexist in one database file, which is the CLI norm.
- The CLI creates the database parent directory if it does not exist. The
  default path is `~/.sage/spine/spine.db` (or `.sage/spine/spine.db` with no
  home directory); `--db` is global and overrides `SAGE_SPINE_DB`.

### Alert lifecycle

- `open_degraded_incident` validates non-empty channel and summary and
  `max_sends >= 1`, then inserts `pending`/`open`/`sends = 0`/`owed = 1` with
  two distinct UUIDv7 ids (outbox id and incident id).
- A channel is active while the incident is open **or** the outbox is
  `pending`, `sent`, `arrived`, or `stale`. A second open on an active channel
  is a `Conflict`, backed by a partial unique index.
- `mark_healthy` updates only `incident_state` for an open incident; it never
  touches the outbox, `owed`, or send counters. The alert remains deliverable
  after the incident closes.
- `Degraded`, `Send`, `Abandon`, `Arrive`, `Receipt`, `Fail`, `Crash`, and
  `Recover` in the in-memory model follow the `SpineAlert.tla` guards exactly.
  A rejected event is a `Validation` error and leaves the model unchanged.
- `check_invariants` reports all violations at once: `OwedIsDurable`,
  `AtMostOnceOutsideCrash`, `SendsBounded`, `EventuallySettled`.
- Bounded BFS tests (`max_sends` 2 and 3, depth 40) assert the invariants on
  every reachable state and confirm `Delivered`, `Abandoned`, `Stale`, and
  `ambiguous > 0` are reachable. There is no `Mem` state in the enum.

### Delivery and retry

- `flush_pending` snapshots pending rows in `created_at, id` order.
- A row with `sends >= max_sends` is abandoned without an HTTP request.
- Otherwise `begin_send` moves it to `sent` and increments `sends`.
- The POST carries `chat_id`, `text` (the summary), `outbox_id`,
  `incident_id`, `channel_key`, and `client_msg_id`, plus `Idempotency-Key`.
  The optional bot token becomes a bearer header; it is not added to the URL.
- `client_msg_id` is `<outbox_id>:attempt:<sends>`, unique per attempt and
  recorded in the receipt.
- The remote id is `message_id`, else `result.message_id`, else `"ok"`.
- A 2xx marks `arrived`, then atomically `delivered` + receipt. A non-2xx,
  transport error, or body-read error marks `sent -> pending`; the row stays
  owed until the budget is exhausted and `abandon_pending` succeeds.
- Each attempt has a 5-second timeout (`DELIVERY_TIMEOUT`).

### Crash recovery

- `recover_after_restart` is explicit. It moves every `sent` or `arrived` row
  to `pending` and increments `ambiguous`; it never touches `delivered` or
  `abandoned`.
- It is idempotent for already-recovered rows (`recovered = 0`), and a
  recovered row can be sent again within its budget.
- The durable store does not persist the intermediate `stale` state; it
  compresses `Crash` + `Recover` into one sweep. `stale` remains valid in the
  model, the enum, and the table `CHECK`.

### Usage ledger

- `record_call` inserts the call as supplied. `None` cost becomes SQL `NULL`
  in a nullable `REAL` column; `Some(0.0)` stays a real zero.
- `record_tool_result` inserts against an existing call; the foreign key
  rejects unknown calls and `ON DELETE CASCADE` ties results to calls.
- `list_calls` filters by optional agent and orders `created_at DESC, id DESC`.
- `rollup` returns counts, token sums, `known_cost_usd =
  COALESCE(SUM(cost_usd), 0.0)`, `unknown_cost_calls`, tool-result totals, and
  failed tool results. Known cost and unknown count must be read together.
- The CLI has no tool-result subcommand; tool results are library-only.

### Telemetry and redaction

- `ATTR_GEN_AI_*` and `ATTR_SAGE_*` constants match `SPEC.md` exactly.
- `build_turn_span` emits `sage.turn` with trace, agent, turn, optional badge
  session, and outcome. It has no secrets parameter and does not scrub.
- `build_gen_ai_span` emits `gen_ai.request` with all nine attributes and
  scrubs every string attribute against the caller's secrets.
- `scrub_text` replaces each non-empty secret with `[REDACTED]`;
  `scrub_json` recurses through arrays and object values, leaving keys intact.
- The sender scrubs the bot token from delivery error text. The alert summary
  itself is delivered verbatim and is not scrubbed.

### CLI behavior

- Every successful command prints one compact JSON line to stdout.
- Runtime errors exit `1` and `main` prints `spine: {error:#}` to stderr;
  clap usage errors exit `2` and help/version exit `0`.
- `alert-open`, `alert-healthy`, `alert-recover`, `alert-flush`, `alert-list`,
  `ledger-record-call`, `ledger-rollup`, and `ledger-list` are the complete
  subcommand set.
- The CLI opens only the store or ledger each subcommand needs, against the
  same `--db` path.

## Contracts and Interfaces

### CLI contract

| Command | Required inputs | Output |
| --- | --- | --- |
| `alert-open` | `--channel`, `--summary`; optional `--max-sends` (3) | `AlertOutboxRow` |
| `alert-healthy` | `--channel` | `{"channel":…,"status":"healthy"}` |
| `alert-recover` | none | `{"recovered": n}` |
| `alert-flush` | `--endpoint`, `--chat-id`; optional `--bot-token` | `{"delivered": n}` |
| `alert-list` | none | `AlertOutboxRow[]` |
| `ledger-record-call` | trace/agent/model/provider, input/output tokens; optional cost | `UsageCall` |
| `ledger-rollup` | optional `--agent-id` | `UsageRollup` |
| `ledger-list` | optional `--agent-id`, `--limit` (50) | `UsageCall[]` |

### Store and ledger contract

`SpineStore` methods: `open`, `open_in_memory`,
`open_degraded_incident`, `mark_healthy`, `recover_after_restart`,
`list_pending`, `list_all`, `begin_send`, `mark_arrived`, `record_receipt`,
`mark_send_failed`, `abandon_pending`.

`UsageLedger` methods: `open`, `open_in_memory`, `record_call`,
`record_tool_result`, `list_calls`, `rollup`.

All state-changing store methods are guarded, single-row, immediate-transaction
updates. Missing rows return `NotFound`; rows failing a guard return `Conflict`;
empty required fields and zero `max_sends` return `Validation`.

### HTTP delivery contract

Request JSON:

```json
{
  "chat_id": "424242",
  "text": "degraded: primary database unavailable",
  "outbox_id": "<uuid>",
  "incident_id": "<uuid>",
  "channel_key": "ops",
  "client_msg_id": "<outbox-id>:attempt:1"
}
```

Headers: `Idempotency-Key: <client_msg_id>` and, when configured,
`Authorization: Bearer <bot_token>`. Any HTTP 2xx is success. A remote id is
read from `message_id`, else `result.message_id`, else `"ok"`.

### SQLite contract

`alert_outbox` columns: `id`, `channel_key`, `incident_id`, `summary`,
`outbox_state`, `incident_state`, `sends`, `max_sends`, `owed`, `ambiguous`,
`created_at`, `updated_at`, with `CHECK` constraints on states, `max_sends`,
and `owed`. Partial unique index `idx_outbox_active_channel`.

`delivery_receipts` columns: `outbox_id` (PK, FK to `alert_outbox`,
`ON DELETE RESTRICT`), `client_msg_id` (unique), `remote_msg_id`,
`recorded_at`.

`usage_calls` columns: `id`, `trace_id`, `agent_id`, `model`, `provider`,
`input_tokens`, `output_tokens`, nullable `cost_usd`, `created_at`.
`usage_tool_results` columns: `id`, `call_id` (FK, cascade), `trace_id`,
`agent_id`, `tool_name`, `ok`, `duration_ms`, `created_at`.

## Deployment, Operations, and Observability

- Deployment unit: one Rust binary or an embedded library in a host process.
  State is local SQLite; there is no network service to start.
- Runtime assumptions: filesystem write access to the database path; an HTTP
  endpoint reachable from the process; `reqwest` with rustls for TLS.
- Concurrency: each store guards its connection with a `Mutex`; transactions
  are `IMMEDIATE` for writes, and `busy_timeout` is 5 seconds. Multiple
  processes on one database rely on SQLite locking.
- Recovery is an operator responsibility: run `alert-recover` after a restart
  before flushing. Otherwise interrupted `sent`/`arrived` rows are invisible to
  `list_pending`.
- Observability is row-derived: outbox state, sends, ambiguity, receipts, and
  ledger rollups are the durable signals. The crate returns `SpanEvent`
  values but installs no exporter; the `tracing` dependency is present but no
  tracing calls exist in `src/`.
- Secret handling: pass bot tokens as `--bot-token` (or
  `DeliveryTarget.bot_token`) even when they are embedded in the endpoint URL,
  so delivery-error scrubbing can match them. Telemetry redaction applies only
  when secrets are supplied to a scrubbing helper.

## Audit Findings

| Finding | Evidence | Impact |
| --- | --- | --- |
| No `incidents` table | `store.rs::SCHEMA_SQL` creates only `alert_outbox` and `delivery_receipts`; incident state is a column. | `SPEC.md` §3's table list is broader than the code. Incident history is per outbox row, not a separate entity. |
| Opening does not recover | `SpineStore::open` only initializes pragmas/schema; recovery is `recover_after_restart`. | `SPEC.md` says opening or recovering sweeps; callers must explicitly run `alert-recover`. |
| `stale` is not persisted | Recovery updates `sent`/`arrived` directly to `pending`; `stale` appears only in the model and constraints. | The durable protocol compresses Crash+Recover; a row is never observably `stale` in SQLite. |
| Flush hides per-row errors | `flush_pending` maps delivery errors to `mark_send_failed` and returns only a delivered count. | Operators must list rows to see retries/abandonment; the CLI cannot report why a send failed. |
| Endpoint tokens need explicit scrubbing | Delivery errors include the endpoint URL; `delivery_error` scrubs only `target.bot_token`. | A token embedded in `--endpoint` but omitted from `--bot-token` can appear in an error string. |
| Turn spans cannot scrub | `build_turn_span` takes no `secrets` slice. | Callers must never pass secret-bearing strings to turn spans; only `gen_ai` spans scrub. |
| Zero `max_sends` differs by layer | `AlertChannelModel::new(0)` clamps to 1; the store and CLI reject 0. | The model is defensive; the durable/CLI path is strict. Document the CLI behavior, not the clamp. |
| No schema migrations | Both stores use `CREATE TABLE IF NOT EXISTS` only. | A column change has no upgrade path in this crate. |
| Tool results are library-only | No `ledger-record-tool-result` subcommand exists. | CLI users can record calls but not tool outcomes. |
| Summary text is delivered verbatim | `deliver` uses `row.summary` as `text`; no scrub. | A summary containing a secret would be sent to the endpoint. Keep secrets out of summaries. |
| No exporter or scheduler | `build_*_span` returns values; CLI flushes only when invoked. | Hosts own telemetry export and retry cadence. |

## Open Questions

| Question | Why it remains open | What evidence would resolve it |
| --- | --- | --- |
| Should `SpineStore::open` auto-recover interrupted rows? | `SPEC.md` implies it; the code requires an explicit call. | A decision plus either an open-time sweep or a clarified spec. |
| Should recovery persist `stale` before `pending`? | The model has `Stale`; the store goes straight to `pending`. | A schema/state decision and updated conformance tests. |
| Should `flush_pending` expose per-row results? | It currently discards the `Delivery` error and returns a count. | A richer return type plus CLI JSON shape. |
| Should turn spans gain secret scrubbing? | `build_turn_span` has no secrets parameter, unlike `build_gen_ai_span`. | An API change and redaction tests. |
| Should the CLI expose tool results? | The ledger supports them; the CLI does not. | A new subcommand or an explicit decision to keep it library-only. |
| Should any 2xx with `{"ok":false}` be a failure? | The sender treats every 2xx as success and falls back to remote id `"ok"`. | A provider compatibility decision and a test fixture. |
| What is the schema upgrade path? | No version table, migration, or `ALTER` path exists. | A migration plan or an explicit "recreate" policy. |
| Should the summary be scrubbed before delivery? | Alerts may include provider or endpoint details. | A threat model decision and delivery tests with secrets in summaries. |
