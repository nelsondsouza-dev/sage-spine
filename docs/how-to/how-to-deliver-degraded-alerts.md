# How to deliver degraded alerts

This guide shows you how to manage alert delivery state across crashes and HTTP endpoints. No background daemon runs.

## Open a degraded incident

Run `alert-open` with a channel key and summary text (`--max-sends` defaults to `3`):

```sh
spine alert-open --channel ops --summary "degraded: primary database unavailable"
```

Supply `--max-sends` with a value of `1` or greater for a custom retry budget. Passing `0` fails. Opening another incident while `incident_state` is `open` or `outbox_state` is `pending`, `sent`, `arrived`, or `stale` fails with a conflict.

## Flush pending notifications

Deliver queued rows to a Telegram-compatible or loopback HTTP endpoint with `alert-flush`:

```sh
spine alert-flush \
  --endpoint "https://api.telegram.org/bot<TOKEN>/sendMessage" \
  --chat-id "424242" \
  --bot-token "<TOKEN>"
```

When the token appears in the endpoint URL, pass the identical secret to `--bot-token` as well so delivery error redaction scrubs it. Each attempt sends an `Idempotency-Key` header matching `"<outbox_id>:attempt:<sends>"` and enforces a 5-second timeout.

On HTTP `2xx`, the row moves through `arrived` to `delivered` (`owed = false`) atomically with a `delivery_receipts` insert, whereas transport or non-2xx failures return the row to `pending` so subsequent `alert-flush` runs retry until `sends >= max_sends` and then move exhausted rows to `abandoned`. Failures stop there.

## Close a healthy channel

Mark a channel healthy once service recovers:

```sh
spine alert-healthy --channel ops
```

Closing an incident sets `incident_state` to `"closed"` without clearing an unsettled notification. Pending alerts stay deliverable, and the channel rejects new incidents until the outbox settles.

## Recover interrupted sends after restart

If the host process crashed mid-flight, sweep incomplete entries back to `pending` before flushing:

```sh
spine alert-recover
```

Recovery increments `ambiguous` on each reset item because the original HTTP attempt may have reached the destination before termination. Settled entries (`delivered` or `abandoned`) remain untouched, so running `alert-recover` twice prints `{"recovered":0}` on the second pass.

## Inspect and settle via Rust

Call `SpineStore::list_all` or `spine alert-list` to read `outbox_state`, `sends`, `owed`, and `ambiguous`. Library callers driving transitions manually can settle exhausted items directly:

```rust
use sage_spine::store::SpineStore;

let store = SpineStore::open(db_path)?;
store.recover_after_restart(now_ms)?;
store.abandon_pending(outbox_id, now_ms)?; // requires sends >= max_sends
```

See the [CLI and store API reference](../reference/cli-and-store-api.md) for full guard rules and column constraints.
