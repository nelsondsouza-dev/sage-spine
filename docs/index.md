# sage-spine documentation

`sage-spine` provides three local seams over one SQLite WAL database: a crash-safe degraded-turn alert outbox, a nullable-cost model usage ledger, and OpenTelemetry/Sage telemetry helpers. It publishes the `sage_spine` library (`src/lib.rs`) and the `spine` binary (`src/bin/spine.rs`).

| Section | Focus | Links |
| --- | --- | --- |
| Tutorials | Guided walkthrough from an empty database | [Learn sage-spine](tutorials/learn-sage-spine.md) |
| How-to guides | Task recipes for alerts, traces, and ledger calls | [Deliver degraded alerts](how-to/how-to-deliver-degraded-alerts.md), [Record traces and the ledger](how-to/how-to-record-traces-and-ledger.md) |
| Reference | Flags, schemas, state transitions, and API types | [CLI and store API reference](reference/cli-and-store-api.md) |
| Explanation | Protocol invariants, SQLite WAL tradeoffs, and boundaries | [Architecture and design](explanation/architecture-and-design.md) |
| Defaults | Runtime path and output format | Default database `~/.sage/spine/spine.db`, JSON lines on stdout |
