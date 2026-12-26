# sage-spine

`sage-spine` is a Rust crate and CLI for recording agent model usage, emitting redacted telemetry spans, and queuing crash-safe degraded-turn alerts in SQLite. It exposes the `sage_spine` library and the `spine` binary with no background daemon or listening socket.

This is one of the tools I built for Sage, my personal assistant. [How Sage works](https://www.nelsondsouza.dev/work/sage).

```mermaid
flowchart TD
    CLI["spine CLI"] --> STORE["SpineStore"]
    CLI --> LEDGER["UsageLedger"]
    CLI --> SENDER["flush_pending"]
    LIB["Library callers"] --> STORE
    LIB --> LEDGER
    LIB --> TELEM["Telemetry builders"]
    STORE --> MACHINE["AlertChannelModel"]
    STORE --> DB[("SQLite WAL")]
    LEDGER --> DB
    SENDER --> STORE
    SENDER --> HTTP["HTTP alert endpoint"]
```

## Install

**Homebrew (macOS Apple Silicon & Linux):**

```sh
brew tap nelsondsouza-dev/tap
brew install sage-spine
```

**Prebuilt binaries:** Download the archive for your platform and verify it with `SHA256SUMS.txt` on the [GitHub Releases](https://github.com/nelsondsouza-dev/sage-spine/releases) page.

**Cargo ([crates.io](https://crates.io/crates/sage-spine)):**

```sh
cargo binstall sage-spine
# or build from crates.io:
cargo install sage-spine
```

## Quick start

Build the binary and run the local test suite:

```sh
cargo build --bin spine
CARGO_BUILD_JOBS=1 cargo test -- --test-threads=1
```

Open an incident, list the outbox, record model calls with known and unknown cost, and inspect the rollup using a disposable database:

```sh
SPINE_TMP="$(mktemp -d)"
export SAGE_SPINE_DB="$SPINE_TMP/spine.db"

./target/debug/spine alert-open --channel ops --summary "degraded: primary model down"
./target/debug/spine alert-list

./target/debug/spine ledger-record-call \
  --trace-id trace-1 --agent-id agent-1 \
  --model gpt-4o --provider openai \
  --input-tokens 120 --output-tokens 30 --cost-usd 0.042

# Omit --cost-usd when provider pricing is unknown (stored as SQL NULL).
./target/debug/spine ledger-record-call \
  --trace-id trace-2 --agent-id agent-1 \
  --model local-model --provider local \
  --input-tokens 40 --output-tokens 10

./target/debug/spine ledger-rollup --agent-id agent-1
rm -rf "$SPINE_TMP"
```

## Capabilities

- Durable outbox in SQLite WAL for degraded-turn alerts (`pending`, `sent`, `arrived`, `stale`, `delivered`, `abandoned`) with guarded transitions, restart recovery (`alert-recover`), and Telegram-compatible HTTP delivery (`alert-flush`).
- Nullable-cost usage ledger (`UsageLedger`) storing unpriced model calls as SQL `NULL` rather than coercing to `0.0`, while rejecting negative, `NaN`, and `inf` costs at validation and CLI parsing boundaries.
- OpenTelemetry `gen_ai.*` and `sage.*` span constructors (`build_gen_ai_span`, `build_turn_span`) paired with `scrub_text` and `scrub_json` redaction helpers in `sage-spine`.

## Development and checks

Run the local CI script before opening a pull request:

```sh
./scripts/ci.sh
```

All changes to `main` go through a pull request reviewed by `@nelsondsouza-dev` (`.github/CODEOWNERS`).

## Docs

- [Documentation index](docs/index.md)
- [Tutorials](docs/tutorials/index.md): [Walkthrough](docs/tutorials/learn-sage-spine.md)
- [How-to guides](docs/how-to/index.md): [Delivery workflow](docs/how-to/how-to-deliver-degraded-alerts.md), [Trace and billing records](docs/how-to/how-to-record-traces-and-ledger.md)
- [Reference](docs/reference/index.md): [CLI and store API](docs/reference/cli-and-store-api.md)
- [Explanation](docs/explanation/index.md): [Architecture and design](docs/explanation/architecture-and-design.md)

## License

Licensed under the [Apache License, Version 2.0](LICENSE) with attribution preserved in [NOTICE](NOTICE).
