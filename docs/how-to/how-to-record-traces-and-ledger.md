# How-to: record traces and the ledger

Use this guide to emit telemetry with the standard attribute names and to
record model calls and tool results in the nullable-cost ledger.

## Emit a turn span

A turn span carries `sage.trace_id`, `sage.agent_id`, `sage.turn_id`, optional
`sage.badge.session`, and `sage.outcome`. It is named `sage.turn`.

```rust
use sage_spine::telemetry;

let span = telemetry::build_turn_span(
    "trace-1",      // sage.trace_id
    "agent-1",      // sage.agent_id
    "turn-1",       // sage.turn_id
    Some("badge-1"),// sage.badge.session (omit with None)
    "ok",           // sage.outcome
    42,             // at (caller-supplied millisecond timestamp)
);
```

`SpanEvent` is `{ name, at, attrs }` with `attrs: BTreeMap<String, String>`.
Serialize it with `serde_json` and hand it to your exporter; the crate does not
choose one.

> `build_turn_span` does not take secrets and does not scrub. Do not pass
> secret-bearing strings to it expecting redaction.

## Emit a model-call span with redaction

`build_gen_ai_span` adds `gen_ai.system`, `gen_ai.request.model`,
`gen_ai.usage.input_tokens`, and `gen_ai.usage.output_tokens`, and scrubs every
string attribute against the supplied secrets:

```rust
use sage_spine::telemetry;

let span = telemetry::build_gen_ai_span(
    "trace-1",
    "agent-1",
    "turn-1",
    "openai",
    "gpt-4o",
    120,
    30,
    Some("badge-1"),
    "ok",
    &["123456:secret-bot-token", "Bearer sk-live-secret"],
    99,
);
```

Every non-empty secret occurrence in a string value becomes `[REDACTED]`.
Token counts are stringified numbers and are not scrubbed. `scrub_text` and
`scrub_json` are available directly: `scrub_json` recurses through arrays and
object values and leaves keys intact.

## Record a usage call (CLI)

```bash
spine ledger-record-call \
  --trace-id trace-1 \
  --agent-id agent-1 \
  --model gpt-4o \
  --provider openai \
  --input-tokens 120 \
  --output-tokens 30 \
  --cost-usd 0.042
```

Omit `--cost-usd` when the provider reports no cost. The value is stored as
`cost_usd: null`, never `0.0`. To record a genuine zero cost, pass
`--cost-usd 0` explicitly; the row then counts as known.

The CLI generates the call `id` as UUIDv7 and `created_at` from the wall clock
(UTC milliseconds). The JSON response is the stored `UsageCall`.

## Record a usage call (library)

```rust
use sage_spine::ledger::{UsageCall, UsageLedger};

let ledger = UsageLedger::open(db_path)?;
ledger.record_call(&UsageCall {
    id: "call-1".to_owned(),
    trace_id: "trace-1".to_owned(),
    agent_id: "agent-1".to_owned(),
    model: "gpt-4o".to_owned(),
    provider: "openai".to_owned(),
    input_tokens: 120,
    output_tokens: 30,
    cost_usd: Some(0.042), // None stores SQL NULL
    created_at: 1_700_000_000_000,
})?;
```

## Record a tool result (library only)

There is no CLI subcommand for tool results. Library callers record them
against an existing call; the foreign key rejects an unknown `call_id`:

```rust
use sage_spine::ledger::UsageToolResult;

ledger.record_tool_result(&UsageToolResult {
    id: "tool-1".to_owned(),
    call_id: "call-1".to_owned(),
    trace_id: "trace-1".to_owned(),
    agent_id: "agent-1".to_owned(),
    tool_name: "search".to_owned(),
    ok: true,
    duration_ms: 12,
    created_at: 1_700_000_000_500,
})?;
```

## Roll up and list

```bash
spine ledger-rollup                  # all agents
spine ledger-rollup --agent-id agent-1
spine ledger-list --limit 50          # newest first (default limit 50)
spine ledger-list --agent-id agent-1 --limit 10
```

A `UsageRollup` reports `total_calls`, `total_input_tokens`,
`total_output_tokens`, `known_cost_usd` (the `SUM(cost_usd)` over known calls),
`unknown_cost_calls`, `total_tool_results`, and `failed_tool_results`. Always
read `known_cost_usd` next to `unknown_cost_calls`: the sum intentionally
excludes unknown-cost calls.

## Failure modes

- Negative `input_tokens` / `output_tokens` / `duration_ms` violate SQLite
  `CHECK` constraints and return a storage error.
- A tool result for a missing `call_id` fails the foreign key; no partial row
  is written.
- Duplicate call or tool `id` fails the primary key.
- An empty or oversized `limit` is handled by the library: the limit saturates
  at `i64::MAX`; there is no maximum-page validation error.
