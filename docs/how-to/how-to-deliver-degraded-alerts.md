# How-to: deliver degraded alerts

Use this guide to raise a degraded incident, deliver its alert to an HTTP
endpoint (loopback or Telegram `sendMessage`-compatible), retry safely, recover
after a crash, and settle exhausted rows.

## Open an incident

```bash
spine alert-open --channel ops --summary "degraded: primary database unavailable"
```

Options:

- `--channel` (required): the durable channel key. One active incident per
  channel.
- `--summary` (required): the alert text delivered as the message `text`.
- `--max-sends` (optional, default `3`): the maximum number of HTTP attempts.
  Must be at least `1`.

The response is the new `AlertOutboxRow` in `pending` / `open` /
`sends: 0` / `owed: true`. Opening a second incident on a channel with an open
incident or an unsettled outbox (`pending`, `sent`, `arrived`, `stale`) fails
with a conflict.

## Flush pending alerts

```bash
spine alert-flush \
  --endpoint "https://api.telegram.org/bot<TOKEN>/sendMessage" \
  --chat-id "424242" \
  --bot-token "<TOKEN>"
```

`--endpoint` and `--chat-id` are required for `alert-flush`; `--bot-token` is
optional. The response is `{"delivered": <count>}`.

For each `pending` row, in `created_at` order, the sender:

1. Abandons the row without any HTTP request if `sends >= max_sends`.
2. Otherwise marks the row `sent` (`sends += 1`).
3. POSTs JSON `{chat_id, text, outbox_id, incident_id, channel_key,
   client_msg_id}` with an `Idempotency-Key` header equal to `client_msg_id`.
   `client_msg_id` is `"<outbox_id>:attempt:<sends>"` for that attempt.
4. Sends `Authorization: Bearer <bot_token>` only when a non-empty token is
   supplied. The token is never inserted into the URL by the sender; embed it
   in `--endpoint` yourself if your endpoint requires the Telegram
   `/bot<token>/sendMessage` form. When the token appears in the URL, also pass
   the same value as `--bot-token`: delivery-error scrubbing only knows the
   secrets in `DeliveryTarget.bot_token`, not arbitrary URL text.
5. On any HTTP 2xx, marks the row `arrived`, then atomically marks it
   `delivered` with `owed = false` and inserts the `delivery_receipts` row.
   The remote id is read from `message_id`, else `result.message_id`, else the
   literal `"ok"`.
6. On transport failure, a body-read failure, or a non-2xx response, returns
   the row to `pending` (`mark_send_failed`). The per-row delivery error is not
   printed by `flush_pending`; it is scrubbed of the bot token before it
   becomes a `Delivery` error internally.

The HTTP client applies a 5-second timeout to every attempt. A later
`alert-flush` retries rows that are still `pending`.

## Mark the channel healthy

```bash
spine alert-healthy --channel ops
```

This closes the incident (`incident_state: "closed"`) and prints
`{"channel":"ops","status":"healthy"}`. It **never** clears the outbox or the
`owed` flag: a pending, sent, or arrived alert remains deliverable, and the
channel stays blocked for a new degraded incident until the outbox is
delivered or abandoned. If no incident is open for the channel, the command
fails with `not found`.

## Recover after a crash

After any restart, before flushing, run:

```bash
spine alert-recover
```

The response is `{"recovered": <count>}`. Recovery moves every `sent` or
`arrived` row back to `pending` and increments `ambiguous`. Such a row may or
may not have reached the channel, so a resend can duplicate the message; the
`ambiguous` counter records that possibility. `delivered` and `abandoned` rows
are never touched, and running recovery twice is safe (the second run reports
`0` for rows already back in `pending`).

> Opening the store does **not** recover automatically. Rows left in `sent` or
> `arrived` by a crash stay there until `alert-recover` (library:
> `SpineStore::recover_after_restart`) runs. They are not listed by
> `list_pending`, so flush will skip them until recovery.

## Inspect outbox state

```bash
spine alert-list
```

Rows are ordered by `created_at`, then `id`. Each row exposes `outbox_state`,
`incident_state`, `sends`, `max_sends`, `owed`, and `ambiguous`.

## Settle an exhausted alert

Run `alert-flush` until the row shows `abandoned` / `owed: false`, or drive the
library directly:

```rust
use sage_spine::store::SpineStore;

let store = SpineStore::open(db_path)?;
store.abandon_pending(outbox_id, now_ms)?; // requires sends >= max_sends
```

Abandoning before the budget is spent is a conflict and leaves the row
`pending` and owed. Once abandoned (or delivered) and the incident is closed
with `alert-healthy`, the same channel may open a fresh incident with a reset
send budget.

## Library flow

```rust
use sage_spine::sender::{flush_pending, DeliveryTarget, HttpAlertClient};
use sage_spine::store::SpineStore;

let store = SpineStore::open(db_path)?;
store.recover_after_restart(now_ms)?;
let client = HttpAlertClient::new(DeliveryTarget {
    endpoint_url: "https://api.telegram.org/bot<TOKEN>/sendMessage".to_owned(),
    bot_token: Some("<TOKEN>".to_owned()),
    chat_id: "424242".to_owned(),
});
let delivered = flush_pending(&store, &client, now_ms).await?;
```

Fine-grained store methods, in delivery order, are `begin_send`,
`mark_arrived`, `record_receipt`, `mark_send_failed`, and `abandon_pending`.
Every guarded transition is a single conditional `UPDATE` in an immediate
transaction; a failed guard leaves the row unchanged and returns `Conflict`
(existing row) or `NotFound` (missing row).
