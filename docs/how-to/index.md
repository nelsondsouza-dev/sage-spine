# How-to guides

How-to guides are task-oriented recipes. Each states the goal, the command or
library calls, the observable result, and the failure modes.

- [Record traces and the ledger](how-to-record-traces-and-ledger.md) — emit
  redacted `sage.*` / `gen_ai.*` span events and record usage calls and tool
  results with nullable cost.
- [Deliver degraded alerts](how-to-deliver-degraded-alerts.md) — open an
  incident, flush the outbox to a Telegram-compatible endpoint, retry within
  the send budget, recover after a crash, and abandon exhausted rows.

For exact flags and error messages, see the
[reference](../reference/index.md). For the reasoning behind the invariants, see
[architecture and invariants](../explanation/architecture-and-invariants.md).
