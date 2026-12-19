# Learn sage-spine

In this lesson we walk through `spine` end to end using a disposable SQLite file and a local loopback HTTP listener.

Every command produces compact JSON on stdout and removes no existing system files. Cleaning up at the end leaves your machine untouched so you can repeat the sequence cleanly.

## Prerequisites

Ensure you have a checkout of this repository, a Rust toolchain, a POSIX shell, and `python3`. Run every command from the repository root.

## Clean workspace and build

Let's isolate all state in a temporary directory and pick a free loopback port dynamically:

```sh
export SPINE_DIR="$(mktemp -d)"
export SAGE_SPINE_DB="$SPINE_DIR/spine.db"
export SPINE_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
```

Now compile the `spine` binary:

```sh
cargo build --bin spine
```

```text
Finished `dev` profile [unoptimized + debuginfo] target(s)
```

Cargo places the compiled binary at `./target/debug/spine`.

## Raise a degraded incident

Open an incident on `tutorial-channel`:

```sh
./target/debug/spine alert-open \
  --channel tutorial-channel \
  --summary "degraded: primary model unavailable"
```

```json
{"id":"01a28efa-6869-73f8-a200-0637e6e3e844","channel_key":"tutorial-channel","incident_id":"01a28efa-6869-73f8-a200-0638383b10c9","summary":"degraded: primary model unavailable","outbox_state":"pending","incident_state":"open","sends":0,"max_sends":3,"owed":true,"ambiguous":0,"created_at":1797695105129,"updated_at":1797695105129}
```

Notice that `outbox_state` is `"pending"`, `incident_state` is `"open"`, `owed` is `true`, and `id` and `incident_id` are distinct UUIDv7 values.

Try opening a second incident on the same channel while the first is still unsettled:

```sh
./target/debug/spine alert-open \
  --channel tutorial-channel \
  --summary "second incident"
echo "exit=$?"
```

```text
spine: conflict: active degraded incident already exists for channel "tutorial-channel": outbox_id=01a28efa-6869-73f8-a200-0637e6e3e844, incident_id=01a28efa-6869-73f8-a200-0638383b10c9, outbox_state=Pending, incident_state=Open
exit=1
```

SQLite's partial unique index and the application guard both block a second active row per channel.

## Start a receiver and flush

Let's start a tiny HTTP listener in the background on `$SPINE_PORT` that accepts POST requests and returns a Telegram-shaped JSON receipt:

```sh
python3 - <<'PY' > "$SPINE_DIR/server.log" 2>&1 &
import os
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

HTTPServer(("127.0.0.1", int(os.environ["SPINE_PORT"])), Handler).serve_forever()
PY
HTTP_PID=$!
sleep 0.2
```

Flush the pending outbox row to that receiver:

```sh
./target/debug/spine alert-flush \
  --endpoint "http://127.0.0.1:$SPINE_PORT/sendMessage" \
  --chat-id 424242
```

```json
{"delivered":1}
```

Inspect the outbox and the receiver log:

```sh
./target/debug/spine alert-list
cat "$SPINE_DIR/server.log"
```

```text
[{"id":"01a28efa-6869-73f8-a200-0637e6e3e844","channel_key":"tutorial-channel","incident_id":"01a28efa-6869-73f8-a200-0638383b10c9","summary":"degraded: primary model unavailable","outbox_state":"delivered","incident_state":"open","sends":1,"max_sends":3,"owed":false,"ambiguous":0,"created_at":1797695105129,"updated_at":1797695105387}]
received: {"channel_key":"tutorial-channel","chat_id":"424242","client_msg_id":"01a28efa-6869-73f8-a200-0637e6e3e844:attempt:1","incident_id":"01a28efa-6869-73f8-a200-0638383b10c9","outbox_id":"01a28efa-6869-73f8-a200-0637e6e3e844","text":"degraded: primary model unavailable"}
```

Notice `outbox_state` changed to `"delivered"` and `owed` became `false`, while `incident_state` stayed `"open"`. Stop the temporary receiver now:

```sh
kill "$HTTP_PID"
wait "$HTTP_PID" 2>/dev/null || true
```

## Close the incident and inspect retry state

Mark `tutorial-channel` healthy, open a second incident on `crash-channel`, and flush against an unbound port so delivery fails:

```sh
./target/debug/spine alert-healthy --channel tutorial-channel
./target/debug/spine alert-open \
  --channel crash-channel \
  --summary "degraded: closed port retry"
CLOSED_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
./target/debug/spine alert-flush \
  --endpoint "http://127.0.0.1:$CLOSED_PORT/sendMessage" \
  --chat-id 424242
./target/debug/spine alert-recover
./target/debug/spine alert-list
```

```text
{"channel":"tutorial-channel","status":"healthy"}
{"id":"01a28efa-699f-7149-b8fa-324c7f397e5f","channel_key":"crash-channel","incident_id":"01a28efa-699f-7149-b8fa-324de36fbd89","summary":"degraded: closed port retry","outbox_state":"pending","incident_state":"open","sends":0,"max_sends":3,"owed":true,"ambiguous":0,"created_at":1797695105439,"updated_at":1797695105439}
{"delivered":0}
{"recovered":0}
[{"id":"01a28efa-6869-73f8-a200-0637e6e3e844","channel_key":"tutorial-channel","incident_id":"01a28efa-6869-73f8-a200-0638383b10c9","summary":"degraded: primary model unavailable","outbox_state":"delivered","incident_state":"closed","sends":1,"max_sends":3,"owed":false,"ambiguous":0,"created_at":1797695105129,"updated_at":1797695105425},{"id":"01a28efa-699f-7149-b8fa-324c7f397e5f","channel_key":"crash-channel","incident_id":"01a28efa-699f-7149-b8fa-324de36fbd89","summary":"degraded: closed port retry","outbox_state":"pending","incident_state":"open","sends":1,"max_sends":3,"owed":true,"ambiguous":0,"created_at":1797695105439,"updated_at":1797695105525}]
```

Because `alert-flush` handles HTTP failures by returning `sent` rows to `pending` immediately, `alert-recover` finds `0` interrupted rows while `crash-channel` retains `sends: 1` and `owed: true`.

## Record known, unknown, and invalid costs

Log one model call with explicit pricing (`0.042`) and one call with omitted pricing:

```sh
./target/debug/spine ledger-record-call \
  --trace-id trace-tutorial-1 \
  --agent-id agent-tutorial \
  --model gpt-4o \
  --provider openai \
  --input-tokens 120 \
  --output-tokens 30 \
  --cost-usd 0.042

./target/debug/spine ledger-record-call \
  --trace-id trace-tutorial-2 \
  --agent-id agent-tutorial \
  --model local-model \
  --provider local \
  --input-tokens 40 \
  --output-tokens 10
```

```text
{"id":"01a28efa-6a32-75cc-b6a2-37802a04174f","trace_id":"trace-tutorial-1","agent_id":"agent-tutorial","model":"gpt-4o","provider":"openai","input_tokens":120,"output_tokens":30,"cost_usd":0.042,"created_at":1797695105586}
{"id":"01a28efa-6a66-7227-bd62-399f9f07ecc8","trace_id":"trace-tutorial-2","agent_id":"agent-tutorial","model":"local-model","provider":"local","input_tokens":40,"output_tokens":10,"cost_usd":null,"created_at":1797695105638}
```

Notice that omitting `--cost-usd` records `"cost_usd":null` rather than `0.0`. Next, verify that negative and non-finite costs (`-0.01`, `NaN`, `inf`) are rejected before touching SQLite:

```sh
for bad in -0.01 NaN inf; do
  ./target/debug/spine ledger-record-call \
    --trace-id trace-bad --agent-id agent-tutorial --model gpt-4o --provider openai \
    --input-tokens 10 --output-tokens 5 --cost-usd "$bad"
  echo "exit=$?"
done
```

```text
error: invalid value '-0.01' for '--cost-usd <COST_USD>': validation error: usage call cost_usd must be finite and non-negative, got -0.01

For more information, try '--help'.
exit=2
error: invalid value 'NaN' for '--cost-usd <COST_USD>': validation error: usage call cost_usd must be finite and non-negative, got NaN

For more information, try '--help'.
exit=2
error: invalid value 'inf' for '--cost-usd <COST_USD>': validation error: usage call cost_usd must be finite and non-negative, got inf

For more information, try '--help'.
exit=2
```

Every invalid cost exits `2` at argument parsing without polluting the ledger.

## Aggregate and list usage

Run `ledger-rollup` and `ledger-list` for `agent-tutorial`:

```sh
./target/debug/spine ledger-rollup --agent-id agent-tutorial
./target/debug/spine ledger-list --agent-id agent-tutorial --limit 10
```

```text
{"total_calls":2,"total_input_tokens":160,"total_output_tokens":40,"known_cost_usd":0.042,"unknown_cost_calls":1,"total_tool_results":0,"failed_tool_results":0}
[{"id":"01a28efa-6a66-7227-bd62-399f9f07ecc8","trace_id":"trace-tutorial-2","agent_id":"agent-tutorial","model":"local-model","provider":"local","input_tokens":40,"output_tokens":10,"cost_usd":null,"created_at":1797695105638},{"id":"01a28efa-6a32-75cc-b6a2-37802a04174f","trace_id":"trace-tutorial-1","agent_id":"agent-tutorial","model":"gpt-4o","provider":"openai","input_tokens":120,"output_tokens":30,"cost_usd":0.042,"created_at":1797695105586}]
```

Look at the rollup: `known_cost_usd` sums to `0.042` over priced calls while `unknown_cost_calls` counts `1` separately. You verified both pricing modes.

## Tear down

Delete the temporary workspace and unset your exports. All local state is gone.

```sh
rm -rf "$SPINE_DIR"
unset SPINE_DIR SAGE_SPINE_DB SPINE_PORT CLOSED_PORT HTTP_PID
```

Read [how to deliver degraded alerts](../how-to/how-to-deliver-degraded-alerts.md) or [architecture and design](../explanation/architecture-and-design.md) next.
