use rusqlite::{params, TransactionBehavior};
use uuid::Uuid;

use super::{
    fetch_one_opt, fetch_rows, is_unique_violation, AlertOutboxRow, DeliveryReceipt, SpineStore,
    COLUMNS,
};
use crate::error::{Result, SpineError};

fn validate_receipt_fields(
    outbox_id: &str,
    client_msg_id: &str,
    remote_msg_id: &str,
) -> Result<()> {
    for (name, val) in [
        ("outbox_id", outbox_id),
        ("client_msg_id", client_msg_id),
        ("remote_msg_id", remote_msg_id),
    ] {
        if val.trim().is_empty() {
            return Err(SpineError::Validation(format!("{name} must not be empty")));
        }
    }
    Ok(())
}

struct ReceiptTransition {
    expected_state: &'static str,
    op_name: &'static str,
    update_sql: &'static str,
}

impl SpineStore {
    pub fn open_degraded_incident(
        &self,
        channel_key: &str,
        summary: &str,
        max_sends: u32,
        now: i64,
    ) -> Result<AlertOutboxRow> {
        if channel_key.trim().is_empty() {
            return Err(SpineError::Validation(
                "channel_key must not be empty".into(),
            ));
        }
        if summary.trim().is_empty() {
            return Err(SpineError::Validation("summary must not be empty".into()));
        }
        if max_sends == 0 {
            return Err(SpineError::Validation(
                "max_sends must be at least 1".into(),
            ));
        }

        let id = Uuid::now_v7().to_string();
        let mut incident_id = Uuid::now_v7().to_string();
        while incident_id == id {
            incident_id = Uuid::now_v7().to_string();
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let active = fetch_one_opt(
            &tx,
            &format!(
                "SELECT {COLUMNS} FROM alert_outbox WHERE channel_key = ?1 \
                 AND (incident_state = 'open' \
                      OR outbox_state IN ('pending', 'sent', 'arrived', 'stale')) LIMIT 1"
            ),
            params![channel_key],
        )?;
        if let Some(existing) = active {
            return Err(SpineError::Conflict(format!(
                "active degraded incident already exists for channel {channel_key:?}: \
                 outbox_id={}, incident_id={}, outbox_state={:?}, incident_state={:?}",
                existing.id, existing.incident_id, existing.outbox_state, existing.incident_state
            )));
        }

        let inserted = tx.execute(
            "INSERT INTO alert_outbox \
             (id, channel_key, incident_id, summary, outbox_state, incident_state, \
              sends, max_sends, owed, ambiguous, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, 'pending', 'open', 0, ?5, 1, 0, ?6, ?6)",
            params![&id, channel_key, &incident_id, summary, max_sends, now],
        );
        match inserted {
            Ok(_) => {}
            Err(e) if is_unique_violation(&e) => {
                return Err(SpineError::Conflict(format!(
                    "active degraded incident already exists for channel {channel_key:?}: {e}"
                )));
            }
            Err(e) => return Err(e.into()),
        }

        let row = Self::fetch_by_id(&tx, &id)?.ok_or_else(|| {
            SpineError::NotFound(format!("outbox row not found after insert: {id}"))
        })?;
        tx.commit()?;
        Ok(row)
    }

    pub fn mark_healthy(&self, channel_key: &str, now: i64) -> Result<()> {
        if channel_key.trim().is_empty() {
            return Err(SpineError::Validation(
                "channel_key must not be empty".into(),
            ));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Only the incident state changes here. The outbox row (state and
        // owed flag) is deliberately left untouched: closing an incident
        // must never clear an alert that is still owed to the channel.
        let changed = tx.execute(
            "UPDATE alert_outbox SET incident_state = 'closed', updated_at = ?1 \
             WHERE channel_key = ?2 AND incident_state = 'open'",
            params![now, channel_key],
        )?;
        if changed == 0 {
            return Err(SpineError::NotFound(format!(
                "no open incident for channel {channel_key:?}"
            )));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn recover_after_restart(&self, now: i64) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Rows interrupted mid-delivery (sent but not confirmed, or arrived
        // but no receipt recorded) become ambiguous: they may or may not
        // have reached the channel, so they return to pending for a resend.
        // Delivered and abandoned rows are settled and never touched.
        let recovered = tx.execute(
            "UPDATE alert_outbox SET outbox_state = 'pending', \
             ambiguous = ambiguous + 1, updated_at = ?1 \
             WHERE outbox_state IN ('sent', 'arrived')",
            params![now],
        )?;
        tx.commit()?;
        Ok(recovered)
    }

    pub fn list_pending(&self) -> Result<Vec<AlertOutboxRow>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows = fetch_rows(
            &tx,
            &format!(
                "SELECT {COLUMNS} FROM alert_outbox WHERE outbox_state = 'pending' \
                 ORDER BY created_at ASC, id ASC"
            ),
            [],
        )?;
        tx.commit()?;
        Ok(rows)
    }

    pub fn list_all(&self) -> Result<Vec<AlertOutboxRow>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows = fetch_rows(
            &tx,
            &format!("SELECT {COLUMNS} FROM alert_outbox ORDER BY created_at ASC, id ASC"),
            [],
        )?;
        tx.commit()?;
        Ok(rows)
    }

    pub fn begin_send(&self, outbox_id: &str, now: i64) -> Result<AlertOutboxRow> {
        self.apply_guarded_update(
            "begin_send",
            outbox_id,
            now,
            "UPDATE alert_outbox SET outbox_state = 'sent', sends = sends + 1, \
             updated_at = ?1 WHERE id = ?2 AND outbox_state = 'pending' AND sends < max_sends",
        )
    }

    pub fn mark_arrived(&self, outbox_id: &str, now: i64) -> Result<AlertOutboxRow> {
        self.apply_guarded_update(
            "mark_arrived",
            outbox_id,
            now,
            "UPDATE alert_outbox SET outbox_state = 'arrived', updated_at = ?1 \
             WHERE id = ?2 AND outbox_state = 'sent'",
        )
    }

    pub fn record_receipt(
        &self,
        outbox_id: &str,
        client_msg_id: &str,
        remote_msg_id: &str,
        now: i64,
    ) -> Result<DeliveryReceipt> {
        self.record_receipt_from_state(
            &ReceiptTransition {
                expected_state: "arrived",
                op_name: "record_receipt",
                update_sql: "UPDATE alert_outbox SET outbox_state = 'delivered', owed = 0, \
                 updated_at = ?1 WHERE id = ?2 AND outbox_state = 'arrived'",
            },
            outbox_id,
            client_msg_id,
            remote_msg_id,
            now,
        )
    }

    /// Atomically advance a `sent` outbox row directly to `delivered` and
    /// record its delivery receipt in a single SQLite transaction.
    pub fn record_arrived_receipt(
        &self,
        outbox_id: &str,
        client_msg_id: &str,
        remote_msg_id: &str,
        now: i64,
    ) -> Result<DeliveryReceipt> {
        self.record_receipt_from_state(
            &ReceiptTransition {
                expected_state: "sent",
                op_name: "record_arrived_receipt",
                update_sql: "UPDATE alert_outbox SET outbox_state = 'delivered', owed = 0, \
                 updated_at = ?1 WHERE id = ?2 AND outbox_state = 'sent'",
            },
            outbox_id,
            client_msg_id,
            remote_msg_id,
            now,
        )
    }

    fn record_receipt_from_state(
        &self,
        transition: &ReceiptTransition,
        outbox_id: &str,
        client_msg_id: &str,
        remote_msg_id: &str,
        now: i64,
    ) -> Result<DeliveryReceipt> {
        validate_receipt_fields(outbox_id, client_msg_id, remote_msg_id)?;

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(transition.update_sql, params![now, outbox_id])?;
        if changed == 0 {
            return match Self::fetch_by_id(&tx, outbox_id)? {
                None => Err(SpineError::NotFound(format!(
                    "outbox row not found: {outbox_id}"
                ))),
                Some(row) => Err(SpineError::Conflict(format!(
                    "{} requires outbox_state = {} for outbox {outbox_id}: \
                     outbox_state={:?}, incident_state={:?}, sends={}, max_sends={}, owed={}",
                    transition.op_name,
                    transition.expected_state,
                    row.outbox_state,
                    row.incident_state,
                    row.sends,
                    row.max_sends,
                    row.owed
                ))),
            };
        }

        // The state transition above and this receipt insert commit together:
        // either both land or neither does, so a delivered row always has
        // exactly one durable receipt.
        let inserted = tx.execute(
            "INSERT INTO delivery_receipts \
             (outbox_id, client_msg_id, remote_msg_id, recorded_at) VALUES (?1, ?2, ?3, ?4)",
            params![outbox_id, client_msg_id, remote_msg_id, now],
        );
        match inserted {
            Ok(_) => {}
            Err(e) if is_unique_violation(&e) => {
                return Err(SpineError::Conflict(format!(
                    "delivery receipt conflict for outbox {outbox_id} \
                     (client_msg_id {client_msg_id:?}): {e}"
                )));
            }
            Err(e) => return Err(e.into()),
        }

        let receipt = DeliveryReceipt {
            outbox_id: outbox_id.to_string(),
            client_msg_id: client_msg_id.to_string(),
            remote_msg_id: remote_msg_id.to_string(),
            recorded_at: now,
        };
        tx.commit()?;
        Ok(receipt)
    }

    pub fn mark_send_failed(&self, outbox_id: &str, now: i64) -> Result<AlertOutboxRow> {
        self.apply_guarded_update(
            "mark_send_failed",
            outbox_id,
            now,
            "UPDATE alert_outbox SET outbox_state = 'pending', updated_at = ?1 \
             WHERE id = ?2 AND outbox_state = 'sent'",
        )
    }

    pub fn abandon_pending(&self, outbox_id: &str, now: i64) -> Result<AlertOutboxRow> {
        self.apply_guarded_update(
            "abandon_pending",
            outbox_id,
            now,
            "UPDATE alert_outbox SET outbox_state = 'abandoned', owed = 0, updated_at = ?1 \
             WHERE id = ?2 AND outbox_state = 'pending' AND sends >= max_sends",
        )
    }
}
