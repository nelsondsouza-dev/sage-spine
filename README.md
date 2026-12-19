# sage-spine

`sage-spine` is the shared event spine for Sage agent runs. It provides three
small, independent seams over one SQLite WAL database:

- **Telemetry attributes and redaction** for trace, agent, turn, model, token,
  and outcome data, using OpenTelemetry `gen_ai.*` and Sage `sage.*` names.
- **A crash-safe degraded-turn alert outbox** (ADR-0051): a `SpineAlert.tla`-
  conformant incident/outbox state machine, durable `pending`/`sent`/`arrived`
  rows, bounded retries, idempotent HTTP delivery, and Telegram `sendMessage`-
  compatible payloads.
- **A nullable-cost usage ledger** (ADR-0039): per-call token counts and model
  cost, with unknown cost stored as SQL `NULL` and never coerced to `0.0`.

The crate exposes a library (`sage_spine`) and a JSON-emitting CLI (`spine`).
It does not run a server or a background scheduler; an operator or host process
calls the library or the CLI commands.

## Architecture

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

## Quick start

Build and inspect the CLI:

```bash
cargo build --offline
cargo run --offline --bin spine -- --help
cargo run --offline --bin spine -- alert-open --channel ops --summary "degraded: db down"
cargo run --offline --bin spine -- alert-list
```

Record a model call and read the ledger rollup:

```bash
cargo run --offline --bin spine -- ledger-record-call \
  --trace-id trace-1 --agent-id agent-1 \
  --model gpt-4o --provider openai \
  --input-tokens 120 --output-tokens 30 --cost-usd 0.042

# Omit --cost-usd when the provider did not report a cost.
cargo run --offline --bin spine -- ledger-record-call \
  --trace-id trace-2 --agent-id agent-1 \
  --model local-model --provider local \
  --input-tokens 40 --output-tokens 10

cargo run --offline --bin spine -- ledger-rollup --agent-id agent-1
```

Deliver pending alerts to a Telegram-compatible endpoint:

```bash
cargo run --offline --bin spine -- alert-flush \
  --endpoint "https://api.telegram.org/bot<TOKEN>/sendMessage" \
  --chat-id "424242" \
  --bot-token "<TOKEN>"
```

The database defaults to `~/.sage/spine/spine.db`. Override it with `--db` or
`SAGE_SPINE_DB`. `--db` is a global flag and may appear before or after the
subcommand. Tests, lints, and formatting are covered by `cargo test`,
`cargo clippy --all-targets -- -D warnings`, and `cargo fmt --check`.

## Docs

- [Documentation home](docs/index.md)
- [Knowledge map](docs/knowledge-map/sage-spine-knowledge-map.md)
- [End-to-end summary](docs/knowledge-map/sage-spine-summary.md)
- [Tutorial: learn sage-spine](docs/tutorials/learn-sage-spine.md)
- [How-to: deliver degraded alerts](docs/how-to/how-to-deliver-degraded-alerts.md)
- [Reference: CLI and store API](docs/reference/cli-and-store-api.md)
- [Explanation: architecture and invariants](docs/explanation/architecture-and-invariants.md)

## License & Attribution

Licensed under the [Apache License, Version 2.0](LICENSE) with mandatory
attribution preserved in [`NOTICE`](NOTICE) — Copyright 2026 Nelson D'Souza
(Dsouza Data Labs).
