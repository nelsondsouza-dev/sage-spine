# Architecture and design

Long-running agent workflows often lose three critical facts in ephemeral stdout logs: pricing metadata per invocation, guaranteed operator notification when health drops, and correlated trace attributes free of leaked tokens. Keeping those three records durable in one lightweight Rust library avoids running any separate background service.

## Why alerts decouple incident state from delivery

Closing a degraded incident must never cancel an undelivered notification. Should a primary provider fail on one turn and recover on the next, the operator still needs confirmation that degradation happened. Modeling `incident_state` and `outbox_state` separately preserves that guarantee: `alert-healthy` flips only `incident_state` to `closed`, leaving `owed = true` until a `2xx` delivery receipt commits or the retry budget exhausts into `abandoned`.

Four protocol invariants hold across both the pure `AlertChannelModel` state machine and the durable SQLite store:

- **`OwedIsDurable`**: whenever `owed` is true, the outbox sits in a non-settled state (`pending`, `sent`, `arrived`, or `stale`).
- **`AtMostOnceOutsideCrash`**: without a crash recovery sweep (`ambiguous == 0`), an operator receives at most one notification.
- **`SendsBounded`**: total delivery attempts never exceed `max_sends + ambiguous`.
- **`EventuallySettled`**: once a row settles as `delivered` or `abandoned`, `owed` clears inside the same guarded update.

During normal operation, every send attempt carries an `Idempotency-Key` of `"<outbox_id>:attempt:<sends>"`. If the host crashes mid-request between `begin_send` and `record_receipt`, `recover_after_restart` moves `sent` and `arrived` rows back to `pending` and increments `ambiguous`. Explicit startup recovery (`alert-recover`) is preferable to sweeping implicitly inside `SpineStore::open` so read-only commands like `alert-list` never mutate outbox rows unexpectedly.

## Why unknown model cost stays NULL

When an upstream provider omits pricing metadata or runs an unpriced weights file, recording `0.0` silently understates spend and makes unpriced calls indistinguishable from genuinely free invocations. `UsageLedger` therefore stores unpriced entries as SQL `NULL` and reports `known_cost_usd` alongside `unknown_cost_calls`.

To prevent corrupted floating-point inputs from poisoning SQL sums, `validate_cost_usd` rejects negative numbers, `NaN`, and infinities at both the library and CLI boundaries. Strict SQLite schemas (`STRICT` tables, `CHECK (input_tokens >= 0)`, and foreign-key cascades on `usage_tool_results`) push numeric and relational checks directly into the storage engine.

## SQLite WAL concurrency and local boundaries

Both `SpineStore` and `UsageLedger` configure `journal_mode = WAL`, a 5,000 ms `busy_timeout`, `synchronous = NORMAL`, and `foreign_keys = ON`, wrapping one `rusqlite::Connection` in a mutex. Executing mutations inside `IMMEDIATE` transactions ensures `record_receipt` transitions `arrived` to `delivered` and inserts the `delivery_receipts` row atomically without cross-process lock contention.

Designing around a strictly embedded footprint sets clear operational boundaries:

- **Caller-owned scheduling**: the binary spawns no timer loop; host supervisors decide when to invoke `alert-flush` and `alert-recover`.
- **Single-row active channel constraint**: partial unique index `idx_outbox_active_channel` blocks overlapping incidents on the same channel before the prior outbox settles, preventing notification storms during flapping failures.
- **Exporter independence**: span builders return plain `SpanEvent` structs rather than coupling to a specific transport SDK, letting callers forward events to their own collector pipeline.
- **Explicit redaction contract**: `build_gen_ai_span` and `HttpAlertClient` scrub supplied secrets via `scrub_text`, whereas `build_turn_span` takes no secret slice and relies on callers supplying safe identifiers.
