# sage-spine documentation

This documentation follows the [Diátaxis](https://diataxis.fr/) structure:
tutorials teach, how-to guides solve a task, reference states exact contracts,
and explanation describes why the system works the way it does.

## Start here

| If you want to... | Read |
| --- | --- |
| Learn the crate by doing | [Tutorial: learn sage-spine](tutorials/learn-sage-spine.md) |
| Deliver a degraded-turn alert | [How-to: deliver degraded alerts](how-to/how-to-deliver-degraded-alerts.md) |
| Record traces, calls, and costs | [How-to: record traces and ledger](how-to/how-to-record-traces-and-ledger.md) |
| Look up a CLI flag or Rust method | [Reference: CLI and store API](reference/cli-and-store-api.md) |
| Understand the state machine and invariants | [Explanation: architecture and invariants](explanation/architecture-and-invariants.md) |
| See the repository as four knowledge views | [Knowledge map](knowledge-map/sage-spine-knowledge-map.md) |
| Follow a complete end-to-end narrative | [End-to-end summary](knowledge-map/sage-spine-summary.md) |

## The four quadrants

- **[Tutorials](tutorials/index.md)** are guided lessons. Start with a local
  database, record a degraded incident, flush it to a loopback endpoint, and
  record a model call.
- **[How-to guides](how-to/index.md)** are task-oriented recipes for operators
  and host integrators: alert delivery, tracing, ledger rollups, and redaction.
- **[Reference](reference/index.md)** is the observed contract: every CLI flag,
  JSON shape, store method, state value, SQLite table, and delivery rule.
- **[Explanation](explanation/index.md)** covers the reasoning: why the outbox
  is durable, why a healthy turn cannot clear an owed alert, why unknown cost
  is `NULL`, and how `SpineAlert.tla` maps to the Rust state machine.

## Knowledge map

The knowledge-map documents are generated repo-understanding artifacts, not
normative API reference:

- [End-to-end summary](knowledge-map/sage-spine-summary.md) — scope, runtime
  architecture, flows, contracts, audit findings, and open questions.
- [Four-view knowledge map](knowledge-map/sage-spine-knowledge-map.md) —
  factual, procedural, conceptual, and open-question views.

## Scope and source of truth

These pages describe the implementation in `Cargo.toml`, `SPEC.md`,
`src/**/*.rs`, and `tests/e2e_spine.rs`. When documentation and code disagree,
the code is the observed behavior and `SPEC.md` is the stated requirement; the
difference is called out in the summary's audit findings.
