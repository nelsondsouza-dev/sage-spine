# Learn sage-spine

In this tutorial you will build the `spine` CLI, raise a degraded incident,
deliver the alert to a loopback HTTP endpoint, recover an interrupted send,
record usage into the nullable-cost ledger, and produce a redacted telemetry
span. Everything runs locally against a temporary SQLite database.

The tutorial uses `cargo run` for clarity. A built binary works the same way:
`target/debug/spine <command>`.

## Before you start

You need:

- Rust and Cargo (the crate is edition 2021).
- A terminal with `bash` or an equivalent.
- No network access for the core exercise; the loopback endpoint is local.

The crate has no `unwrap()` in library code and forbids `unsafe`. It uses
`thiserror` for library errors and `anyhow` in the CLI.

## Step 1: Build and inspect

```bash
cargo build --offline
cargo run --offline --bin spine -- --help
```

The CLI is named `spine` and requires a subcommand. Every subcommand prints
compact JSON on stdout. Runtime errors print `spine: <context>` on stderr and
exit with status `1`; clap usage errors exit with status `2` (help/version
exit `0`).

Choose a scratch database so the tutorial never touches your real data:

```bash
export SAGE_SPINE_DB=/tmp/sage-spine-tutorial.db
rm -f "$SAGE_SPINE_DB" "$SAGE_SPINE_DB-wal" "$SAGE_SPINE_DB-shm"
```

`--db` also works and takes precedence over the environment variable.

## Step 2: Open a degraded incident

```bash
cargo run --offline --bin spine -- alert-open \
  --channel tutorial-channel \
  --summary "degraded: primary model unavailable"
```

The JSON response is an outbox row with:

- `outbox_state: "pending"`
- `incident_state: "open"`
- `sends: 0`
- `max_sends: 3` (the default)
- `owed: true`
- `ambiguous: 0`

Two different UUIDv7 values are generated: one for `id` and one for
`incident_id`. They are guaranteed to differ. The row is durable immediately;
closing the incident later will not clear it.

Try to open the same channel again:

```bash
cargo run --offline --bin spine -- alert-open \
  --channel tutorial-channel \
  --summary "second incident"
```

The command fails with a conflict because an active incident already exists for
that channel. A channel is active while the incident is open **or** while the
outbox is `pending`, `sent`, `arrived`, or `stale`.

## Step 3: Start a loopback endpoint

In a second terminal, start a tiny HTTP server that accepts any POST and
returns a Telegram-like body. Python 3 is enough:

```bash
python3 - <<'PY'
from http.server import BaseHTTPRequestHandler, HTTPServer

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8", "replace")
        print("received:", body, flush=True)
        payload = b'{"ok":true,"result":{"message_id":9001}}'
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):
        pass

HTTPServer(("127.0.0.1", 8787), Handler).serve_forever()
PY
```

The sender posts JSON with `chat_id`, `text`, `outbox_id`, `incident_id`,
`channel_key`, and `client_msg_id`. It also sends an `Idempotency-Key` header
equal to `client_msg_id`.

## Step 4: Deliver the alert

```bash
cargo run --offline --bin spine -- alert-flush \
  --endpoint http://127.0.0.1:8787/sendMessage \
  --chat-id 424242
```

The command prints `{"delivered":1}`. Inspect the outbox:

```bash
cargo run --offline --bin spine -- alert-list
```

The row is now `outbox_state: "delivered"`, `owed: false`, and `sends: 1`. A
`delivery_receipts` row was written in the same SQLite transaction as the
`delivered` transition. The receipt stores the `client_msg_id` and the
`remote_msg_id` extracted from `result.message_id` (or `message_id`).

Stop the loopback server with Ctrl-C.

## Step 5: Fail a send, then recover after a crash

First close the delivered incident and raise a second one. Flush it against a
port where nothing is listening, so the attempt fails:

```bash
cargo run --offline --bin spine -- alert-healthy --channel tutorial-channel
cargo run --offline --bin spine -- alert-open \
  --channel crash-channel \
  --summary "degraded: crash window"
cargo run --offline --bin spine -- alert-flush \
  --endpoint http://127.0.0.1:9/sendMessage \
  --chat-id 424242
cargo run --offline --bin spine -- alert-list
```

The flush prints `{"delivered":0}`. The row is back in `pending` with
`sends: 1` and `owed: true`: a failed attempt returns `sent -> pending` so a
later flush can retry within the budget.

The harder case is a crash *between* `sent`/`arrived` and the receipt. No CLI
command leaves a row in those states on purpose, so drive the library for
this step:

```rust
use sage_spine::store::SpineStore;

fn simulate_crash(db_path: &std::path::Path) -> sage_spine::Result<()> {
    let store = SpineStore::open(db_path)?;
    let row = store.open_degraded_incident("lib-channel", "degraded", 3, 100)?;
    store.begin_send(&row.id, 101)?; // sent; process "crashes" here
    drop(store);

    let reopened = SpineStore::open(db_path)?;
    let recovered = reopened.recover_after_restart(200)?;
    assert_eq!(recovered, 1);
    Ok(())
}
```

`alert-recover` is the CLI form of the library call. It sweeps rows in `sent`
or `arrived` back to `pending` and increments `ambiguous`. It never touches
`delivered` or `abandoned` rows, and a second run reports `0` once the rows
are back in `pending`. Opening the store alone does **not** recover: run
recovery explicitly after every restart, before flushing.

The durable invariant is: `owed = true` implies the outbox is one of `pending`,
`sent`, `arrived`, or `stale`. Recovery keeps the alert owed, so a later flush
can resend it. If the original attempt did arrive, the channel may see the
message twice; that is exactly why `ambiguous` exists and why the model's
at-most-once guarantee excludes crash windows.

## Step 6: Record model calls and roll them up

Record a call with a known cost:

```bash
cargo run --offline --bin spine -- ledger-record-call \
  --trace-id trace-tutorial-1 \
  --agent-id agent-tutorial \
  --model gpt-4o \
  --provider openai \
  --input-tokens 120 \
  --output-tokens 30 \
  --cost-usd 0.042
```

Record a call with unknown cost by omitting `--cost-usd`:

```bash
cargo run --offline --bin spine -- ledger-record-call \
  --trace-id trace-tutorial-2 \
  --agent-id agent-tutorial \
  --model local-model \
  --provider local \
  --input-tokens 40 \
  --output-tokens 10
```

Roll up the agent:

```bash
cargo run --offline --bin spine -- ledger-rollup --agent-id agent-tutorial
```

The rollup reports `total_calls: 2`, `total_input_tokens: 160`,
`total_output_tokens: 40`, `known_cost_usd: 0.042`, and
`unknown_cost_calls: 1`. The unknown call is stored as SQL `NULL`; it is not a
zero-dollar call. A real zero cost would use `--cost-usd 0` and would **not**
increment `unknown_cost_calls`.

List calls:

```bash
cargo run --offline --bin spine -- ledger-list --agent-id agent-tutorial --limit 10
```

Calls are ordered newest first by `created_at` and then `id`.

## Step 7: Build a redacted span

The telemetry helpers return `SpanEvent` values; the crate does not install an
exporter. A host can serialize the event and send it to its own pipeline.

Illustrative Rust usage:

```rust
use sage_spine::telemetry;

let token = "123456:secret-bot-token";
let span = telemetry::build_gen_ai_span(
    "trace-tutorial-1",
    "agent-tutorial",
    "turn-1",
    "openai",
    "gpt-4o",
    120,
    30,
    Some("badge-session-1"),
    "ok",
    &[token],
    42,
);

assert_eq!(span.name, "gen_ai.request");
assert_eq!(
    span.attrs.get(telemetry::ATTR_GEN_AI_MODEL).map(String::as_str),
    Some("gpt-4o")
);
assert!(!span.attrs.values().any(|value| value.contains(token)));
```

The span carries `gen_ai.system`, `gen_ai.request.model`,
`gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `sage.trace_id`,
`sage.agent_id`, `sage.turn_id`, optional `sage.badge.session`, and
`sage.outcome`. Every string attribute is scrubbed against the supplied secrets
and replaced with `[REDACTED]`.

For nested JSON events, `telemetry::scrub_json` walks arrays and object values
recursively and leaves keys intact.

## Step 8: Clean up

```bash
rm -f /tmp/sage-spine-tutorial.db \
      /tmp/sage-spine-tutorial.db-wal \
      /tmp/sage-spine-tutorial.db-shm
unset SAGE_SPINE_DB
```

## What you learned

- Every command is deterministic JSON over a SQLite WAL database.
- An incident and its outbox are separate durable concepts; closing the
  incident does not cancel the alert.
- Delivery is idempotent per attempt and bounded by `max_sends`.
- Recovery after a crash is explicit (`alert-recover`) and marks ambiguity.
- Unknown cost is `NULL`, not zero, and rollups report both known cost and the
  count of unknown-cost calls.
- Telemetry helpers redact secrets before emission.

Continue with [how-to: deliver degraded alerts](../how-to/how-to-deliver-degraded-alerts.md)
and [reference: CLI and store API](../reference/cli-and-store-api.md).
