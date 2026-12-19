# How to record traces and the ledger

This guide shows you how to emit redacted trace records and persist billing entries safely. Invalid costs fail immediately.

## Construct a turn or model span

Call `build_turn_span` when emitting a turn envelope (`sage.turn`). Supply already-safe strings because it accepts no secret list:

```rust
use sage_spine::telemetry;

let span = telemetry::build_turn_span(
    "trace-1",
    "agent-1",
    "turn-1",
    Some("badge-1"),
    "ok",
    42,
);
```

When recording a request that may contain credential-bearing strings, call `build_gen_ai_span` (`gen_ai.request`) with your active secret slice so every string attribute is scrubbed to `[REDACTED]`:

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

Serialize the returned `SpanEvent` (`{ name, at, attrs }`) to your own exporter pipeline. Call `scrub_text` or `scrub_json` directly to sanitize raw strings or JSON payloads.

## Log a usage call via CLI

Pass `--cost-usd` when provider pricing is known:

```sh
spine ledger-record-call \
  --trace-id trace-1 \
  --agent-id agent-1 \
  --model gpt-4o \
  --provider openai \
  --input-tokens 120 \
  --output-tokens 30 \
  --cost-usd 0.042
```

Omit `--cost-usd` whenever pricing is unavailable so SQLite stores `NULL` rather than coercing to `0.0`. Pass `--cost-usd 0` explicitly for genuine zero-cost requests; negative, `NaN`, and `inf` values fail validation with exit `2`.

## Log calls and tool outcomes in Rust

Open `UsageLedger` in library code to insert both `UsageCall` and child `UsageToolResult` records:

```rust
use sage_spine::ledger::{UsageCall, UsageLedger, UsageToolResult};

let ledger = UsageLedger::open(db_path)?;
ledger.record_call(&UsageCall {
    id: "call-1".to_owned(),
    trace_id: "trace-1".to_owned(),
    agent_id: "agent-1".to_owned(),
    model: "gpt-4o".to_owned(),
    provider: "openai".to_owned(),
    input_tokens: 120,
    output_tokens: 30,
    cost_usd: Some(0.042),
    created_at: 1_700_000_000_000,
})?;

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

Passing an unknown `call_id` fails the foreign-key constraint on `usage_tool_results`. Negative token counts or durations violate SQLite `CHECK` constraints.

## Summarize and inspect rows

Aggregate totals globally or per agent with `ledger-rollup`, and page recent rows newest-first with `ledger-list`:

```sh
spine ledger-rollup --agent-id agent-1
spine ledger-list --agent-id agent-1 --limit 10
```

Read `known_cost_usd` beside `unknown_cost_calls` so unpriced rows are never mistaken for zero spend. Consult the [CLI and store API reference](../reference/cli-and-store-api.md) for table definitions and error variants.
