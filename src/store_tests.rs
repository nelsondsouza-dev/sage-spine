use super::*;

fn locked_conn(store: &SpineStore) -> MutexGuard<'_, Connection> {
    match store.conn.lock() {
        Ok(guard) => guard,
        Err(e) => panic!("store lock poisoned: {e}"),
    }
}

fn expect_conflict<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(SpineError::Conflict(_)) => {}
        Err(e) => panic!("expected Conflict, got error: {e}"),
        Ok(v) => panic!("expected Conflict, got Ok: {v:?}"),
    }
}

fn expect_not_found<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(SpineError::NotFound(_)) => {}
        Err(e) => panic!("expected NotFound, got error: {e}"),
        Ok(v) => panic!("expected NotFound, got Ok: {v:?}"),
    }
}

fn expect_validation<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(SpineError::Validation(_)) => {}
        Err(e) => panic!("expected Validation, got error: {e}"),
        Ok(v) => panic!("expected Validation, got Ok: {v:?}"),
    }
}

fn row_by_id(store: &SpineStore, id: &str) -> Result<AlertOutboxRow> {
    store
        .list_all()?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| SpineError::NotFound(format!("test row missing id: {id}")))
}

fn row_by_channel(store: &SpineStore, channel_key: &str) -> Result<AlertOutboxRow> {
    store
        .list_all()?
        .into_iter()
        .find(|r| r.channel_key == channel_key)
        .ok_or_else(|| SpineError::NotFound(format!("test row missing channel: {channel_key}")))
}

#[test]
fn init_conn_sets_pragmas_and_creates_schema() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    {
        let conn = locked_conn(&store);
        let busy_timeout: i64 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        assert_eq!(busy_timeout, 5000);
        let synchronous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(synchronous, 1, "synchronous NORMAL must read back as 1");
        let foreign_keys: i64 = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        assert_eq!(foreign_keys, 1);

        let mut stmt = conn.prepare(
            "SELECT name FROM sqlite_schema \
             WHERE name IN ('alert_outbox', 'delivery_receipts', 'idx_outbox_active_channel')",
        )?;
        let mut rows = stmt.query([])?;
        let mut names = Vec::new();
        while let Some(row) = rows.next()? {
            names.push(row.get::<_, String>(0)?);
        }
        assert!(names.iter().any(|n| n == "alert_outbox"), "{names:?}");
        assert!(names.iter().any(|n| n == "delivery_receipts"), "{names:?}");
        assert!(
            names.iter().any(|n| n == "idx_outbox_active_channel"),
            "{names:?}"
        );
    }
    Ok(())
}

#[test]
fn file_store_uses_wal_and_rows_survive_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("spine.db");
    let row_id;
    {
        let store = SpineStore::open(&path)?;
        let journal_mode: String = {
            let conn = locked_conn(&store);
            conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?
        };
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let row = store.open_degraded_incident("chan-file", "file degraded", 3, 100)?;
        row_id = row.id.clone();
        let sent = store.begin_send(&row.id, 101)?;
        assert_eq!(sent.outbox_state, OutboxState::Sent);
    }

    let reopened = SpineStore::open(&path)?;
    let rows = reopened.list_all()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, row_id);
    assert_eq!(rows[0].outbox_state, OutboxState::Sent);

    assert_eq!(reopened.recover_after_restart(200)?, 1);
    let recovered = row_by_id(&reopened, &row_id)?;
    assert_eq!(recovered.outbox_state, OutboxState::Pending);
    assert_eq!(recovered.ambiguous, 1);
    Ok(())
}

#[test]
fn open_degraded_incident_creates_pending_open_owed_row() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let row = store.open_degraded_incident("chan-a", "degraded: db down", 3, 1000)?;
    assert_eq!(row.channel_key, "chan-a");
    assert_eq!(row.summary, "degraded: db down");
    assert_eq!(row.outbox_state, OutboxState::Pending);
    assert_eq!(row.incident_state, IncidentState::Open);
    assert_eq!(row.sends, 0);
    assert_eq!(row.max_sends, 3);
    assert!(row.owed);
    assert_eq!(row.ambiguous, 0);
    assert_eq!(row.created_at, 1000);
    assert_eq!(row.updated_at, 1000);
    assert!(!row.id.is_empty());
    assert!(!row.incident_id.is_empty());
    assert_ne!(row.id, row.incident_id);

    let pending = store.list_pending()?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, row.id);
    assert_eq!(store.list_all()?.len(), 1);
    Ok(())
}

#[test]
fn duplicate_active_incident_on_same_channel_is_conflict() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let row = store.open_degraded_incident("chan-a", "first", 3, 100)?;
    expect_conflict(store.open_degraded_incident("chan-a", "second", 3, 101));

    // A different channel is unaffected.
    let other = store.open_degraded_incident("chan-b", "other channel", 3, 101)?;
    assert_ne!(other.id, row.id);

    // Closing the incident does not free the channel while the outbox
    // row is still pending: the alert is still owed.
    store.mark_healthy("chan-a", 102)?;
    expect_conflict(store.open_degraded_incident("chan-a", "third", 3, 103));

    // Sent and arrived rows are likewise still active for the channel.
    store.begin_send(&row.id, 104)?;
    expect_conflict(store.open_degraded_incident("chan-a", "fourth", 3, 105));
    store.mark_arrived(&row.id, 106)?;
    expect_conflict(store.open_degraded_incident("chan-a", "fifth", 3, 107));

    assert_eq!(store.list_all()?.len(), 2);
    Ok(())
}

#[test]
fn mark_healthy_never_clears_pending_outbox() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let row = store.open_degraded_incident("chan-p", "pending alert", 3, 10)?;
    store.mark_healthy("chan-p", 11)?;

    let after = row_by_id(&store, &row.id)?;
    assert_eq!(after.incident_state, IncidentState::Closed);
    assert_eq!(after.outbox_state, OutboxState::Pending);
    assert!(after.owed);
    assert_eq!(after.sends, 0);
    assert_eq!(after.created_at, 10);
    assert_eq!(after.updated_at, 11);

    // The owed alert is still deliverable after the incident closes.
    let pending = store.list_pending()?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, row.id);

    // No open incident remains for this channel.
    expect_not_found(store.mark_healthy("chan-p", 12));
    expect_not_found(store.mark_healthy("chan-never-opened", 12));
    Ok(())
}

#[test]
fn mark_healthy_never_clears_sent_or_arrived_outbox() -> Result<()> {
    let store = SpineStore::open_in_memory()?;

    let sent_row = store.open_degraded_incident("chan-s", "sent alert", 3, 20)?;
    store.begin_send(&sent_row.id, 21)?;
    store.mark_healthy("chan-s", 22)?;
    let after_sent = row_by_id(&store, &sent_row.id)?;
    assert_eq!(after_sent.incident_state, IncidentState::Closed);
    assert_eq!(after_sent.outbox_state, OutboxState::Sent);
    assert_eq!(after_sent.sends, 1);
    assert!(after_sent.owed);
    assert_eq!(after_sent.updated_at, 22);

    let arrived_row = store.open_degraded_incident("chan-a", "arrived alert", 3, 30)?;
    store.begin_send(&arrived_row.id, 31)?;
    store.mark_arrived(&arrived_row.id, 32)?;
    store.mark_healthy("chan-a", 33)?;
    let after_arrived = row_by_id(&store, &arrived_row.id)?;
    assert_eq!(after_arrived.incident_state, IncidentState::Closed);
    assert_eq!(after_arrived.outbox_state, OutboxState::Arrived);
    assert_eq!(after_arrived.sends, 1);
    assert!(after_arrived.owed);
    assert_eq!(after_arrived.updated_at, 33);

    // Neither in-flight row is pending, so nothing is listed as pending.
    assert_eq!(store.list_pending()?.len(), 0);
    Ok(())
}

#[test]
fn happy_path_delivers_records_receipt_and_allows_fresh_incident() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let row = store.open_degraded_incident("chan-d", "deliver me", 3, 100)?;

    let sent = store.begin_send(&row.id, 101)?;
    assert_eq!(sent.outbox_state, OutboxState::Sent);
    assert_eq!(sent.sends, 1);
    assert_eq!(sent.updated_at, 101);

    let arrived = store.mark_arrived(&row.id, 102)?;
    assert_eq!(arrived.outbox_state, OutboxState::Arrived);
    assert!(arrived.owed);

    let receipt = store.record_receipt(&row.id, "client-1", "remote-1", 103)?;
    assert_eq!(receipt.outbox_id, row.id);
    assert_eq!(receipt.client_msg_id, "client-1");
    assert_eq!(receipt.remote_msg_id, "remote-1");
    assert_eq!(receipt.recorded_at, 103);

    let delivered = row_by_id(&store, &row.id)?;
    assert_eq!(delivered.outbox_state, OutboxState::Delivered);
    assert!(!delivered.owed);
    assert_eq!(delivered.updated_at, 103);
    assert_eq!(store.list_pending()?.len(), 0);

    // The receipt row is durable alongside the delivered outbox row.
    {
        let conn = locked_conn(&store);
        let stored: (String, String, i64) = conn.query_row(
            "SELECT client_msg_id, remote_msg_id, recorded_at \
             FROM delivery_receipts WHERE outbox_id = ?1",
            params![&row.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(
            stored,
            ("client-1".to_string(), "remote-1".to_string(), 103)
        );
    }

    // The incident is still open, so the fresh-incident guard still
    // applies until the channel turns healthy.
    expect_conflict(store.open_degraded_incident("chan-d", "too soon", 3, 104));
    store.mark_healthy("chan-d", 105)?;
    let closed = row_by_id(&store, &row.id)?;
    assert_eq!(closed.incident_state, IncidentState::Closed);
    assert_eq!(closed.outbox_state, OutboxState::Delivered);
    assert!(!closed.owed);

    let fresh = store.open_degraded_incident("chan-d", "degraded again", 3, 200)?;
    assert_ne!(fresh.id, row.id);
    assert_ne!(fresh.incident_id, row.incident_id);
    assert_eq!(fresh.outbox_state, OutboxState::Pending);
    assert_eq!(fresh.incident_state, IncidentState::Open);
    assert_eq!(fresh.sends, 0);
    assert_eq!(fresh.ambiguous, 0);
    assert!(fresh.owed);
    Ok(())
}

#[test]
fn record_receipt_guards_and_duplicate_client_msg_id_are_atomic() -> Result<()> {
    let store = SpineStore::open_in_memory()?;

    let pending_row = store.open_degraded_incident("chan-r0", "still pending", 3, 10)?;
    expect_conflict(store.record_receipt(&pending_row.id, "client-0", "remote-0", 11));
    let pending_after = row_by_id(&store, &pending_row.id)?;
    assert_eq!(pending_after.outbox_state, OutboxState::Pending);
    assert!(pending_after.owed);

    let row = store.open_degraded_incident("chan-r1", "receipt target", 3, 20)?;
    store.begin_send(&row.id, 21)?;
    expect_conflict(store.record_receipt(&row.id, "client-1", "remote-1", 22));
    store.mark_arrived(&row.id, 23)?;
    let receipt = store.record_receipt(&row.id, "client-dup", "remote-1", 24)?;
    assert_eq!(receipt.client_msg_id, "client-dup");

    // Reusing the same client_msg_id on another channel must fail as a
    // whole: the transition to delivered is rolled back with the insert.
    let other = store.open_degraded_incident("chan-r2", "second channel", 3, 30)?;
    store.begin_send(&other.id, 31)?;
    store.mark_arrived(&other.id, 32)?;
    expect_conflict(store.record_receipt(&other.id, "client-dup", "remote-2", 33));
    let other_after = row_by_id(&store, &other.id)?;
    assert_eq!(other_after.outbox_state, OutboxState::Arrived);
    assert!(other_after.owed);
    assert_eq!(other_after.updated_at, 32);

    // A fresh client_msg_id for the same row still succeeds, and a
    // second receipt for an already delivered row is a conflict.
    store.record_receipt(&other.id, "client-2", "remote-2", 34)?;
    expect_conflict(store.record_receipt(&other.id, "client-3", "remote-3", 35));
    Ok(())
}

#[test]
fn retry_exhaustion_then_abandon_allows_fresh_incident() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    let row = store.open_degraded_incident("chan-retry", "flaky endpoint", 3, 0)?;

    // Abandoning before the send budget is spent is refused, and the
    // row stays pending and owed.
    expect_conflict(store.abandon_pending(&row.id, 1));
    let early = row_by_id(&store, &row.id)?;
    assert_eq!(early.outbox_state, OutboxState::Pending);
    assert!(early.owed);

    for expected_sends in 1..=3u32 {
        let now = 100 + i64::from(expected_sends);
        let sent = store.begin_send(&row.id, now)?;
        assert_eq!(sent.outbox_state, OutboxState::Sent);
        assert_eq!(sent.sends, expected_sends);
        let failed = store.mark_send_failed(&row.id, now + 10)?;
        assert_eq!(failed.outbox_state, OutboxState::Pending);
        assert_eq!(failed.sends, expected_sends);
        assert!(failed.owed);
    }

    // The budget is spent: no more sends, and abandon now succeeds.
    expect_conflict(store.begin_send(&row.id, 200));
    let abandoned = store.abandon_pending(&row.id, 201)?;
    assert_eq!(abandoned.outbox_state, OutboxState::Abandoned);
    assert!(!abandoned.owed);
    assert_eq!(abandoned.sends, 3);
    assert_eq!(abandoned.updated_at, 201);

    expect_conflict(store.abandon_pending(&row.id, 202));
    expect_conflict(store.begin_send(&row.id, 203));

    store.mark_healthy("chan-retry", 204)?;
    let fresh = store.open_degraded_incident("chan-retry", "degraded afresh", 3, 300)?;
    assert_ne!(fresh.id, row.id);
    assert_eq!(fresh.outbox_state, OutboxState::Pending);
    assert_eq!(fresh.incident_state, IncidentState::Open);
    assert_eq!(fresh.sends, 0);
    assert!(fresh.owed);
    Ok(())
}

#[test]
fn recover_after_restart_resets_sent_and_arrived_only() -> Result<()> {
    let store = SpineStore::open_in_memory()?;

    let pending_row = store.open_degraded_incident("chan-pending", "p", 3, 10)?;

    let sent_row = store.open_degraded_incident("chan-sent", "s", 3, 20)?;
    store.begin_send(&sent_row.id, 21)?;

    let arrived_row = store.open_degraded_incident("chan-arrived", "a", 3, 30)?;
    store.begin_send(&arrived_row.id, 31)?;
    store.mark_arrived(&arrived_row.id, 32)?;

    let delivered_row = store.open_degraded_incident("chan-delivered", "d", 3, 40)?;
    store.begin_send(&delivered_row.id, 41)?;
    store.mark_arrived(&delivered_row.id, 42)?;
    store.record_receipt(&delivered_row.id, "client-rec", "remote-rec", 43)?;

    let abandoned_row = store.open_degraded_incident("chan-abandoned", "x", 1, 50)?;
    store.begin_send(&abandoned_row.id, 51)?;
    store.mark_send_failed(&abandoned_row.id, 52)?;
    store.abandon_pending(&abandoned_row.id, 53)?;

    assert_eq!(store.recover_after_restart(500)?, 2);

    let pending_after = row_by_channel(&store, "chan-pending")?;
    assert_eq!(pending_after.id, pending_row.id);
    assert_eq!(pending_after.outbox_state, OutboxState::Pending);
    assert_eq!(pending_after.ambiguous, 0);
    assert!(pending_after.owed);
    assert_eq!(pending_after.updated_at, 10);

    let sent_after = row_by_channel(&store, "chan-sent")?;
    assert_eq!(sent_after.outbox_state, OutboxState::Pending);
    assert_eq!(sent_after.ambiguous, 1);
    assert_eq!(sent_after.sends, 1);
    assert!(sent_after.owed);
    assert_eq!(sent_after.updated_at, 500);

    let arrived_after = row_by_channel(&store, "chan-arrived")?;
    assert_eq!(arrived_after.outbox_state, OutboxState::Pending);
    assert_eq!(arrived_after.ambiguous, 1);
    assert_eq!(arrived_after.sends, 1);
    assert!(arrived_after.owed);
    assert_eq!(arrived_after.updated_at, 500);

    let delivered_after = row_by_channel(&store, "chan-delivered")?;
    assert_eq!(delivered_after.outbox_state, OutboxState::Delivered);
    assert_eq!(delivered_after.ambiguous, 0);
    assert!(!delivered_after.owed);
    assert_eq!(delivered_after.updated_at, 43);

    let abandoned_after = row_by_channel(&store, "chan-abandoned")?;
    assert_eq!(abandoned_after.outbox_state, OutboxState::Abandoned);
    assert_eq!(abandoned_after.ambiguous, 0);
    assert!(!abandoned_after.owed);
    assert_eq!(abandoned_after.updated_at, 53);

    // Recovery is idempotent once interrupted rows are back to pending,
    // and a recovered row can be sent again within its budget.
    assert_eq!(store.recover_after_restart(501)?, 0);
    assert_eq!(row_by_id(&store, &sent_row.id)?.ambiguous, 1);
    let resent = store.begin_send(&sent_row.id, 502)?;
    assert_eq!(resent.outbox_state, OutboxState::Sent);
    assert_eq!(resent.sends, 2);
    Ok(())
}

#[test]
fn state_guards_and_missing_rows() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    expect_not_found(store.begin_send("missing", 1));
    expect_not_found(store.mark_arrived("missing", 1));
    expect_not_found(store.mark_send_failed("missing", 1));
    expect_not_found(store.abandon_pending("missing", 1));
    expect_not_found(store.record_receipt("missing", "client", "remote", 1));

    let row = store.open_degraded_incident("chan-g", "guards", 3, 10)?;
    expect_conflict(store.mark_arrived(&row.id, 11));
    expect_conflict(store.mark_send_failed(&row.id, 11));
    expect_conflict(store.abandon_pending(&row.id, 11));

    let sent = store.begin_send(&row.id, 12)?;
    assert_eq!(sent.sends, 1);
    expect_conflict(store.begin_send(&row.id, 13));
    expect_conflict(store.record_receipt(&row.id, "client-g", "remote-g", 13));
    // Failed guards changed nothing.
    let after = row_by_id(&store, &row.id)?;
    assert_eq!(after.outbox_state, OutboxState::Sent);
    assert_eq!(after.sends, 1);
    assert_eq!(after.updated_at, 12);

    store.mark_arrived(&row.id, 14)?;
    expect_conflict(store.mark_arrived(&row.id, 15));
    expect_conflict(store.mark_send_failed(&row.id, 15));
    expect_conflict(store.begin_send(&row.id, 15));
    let arrived = row_by_id(&store, &row.id)?;
    assert_eq!(arrived.outbox_state, OutboxState::Arrived);
    assert!(arrived.owed);
    Ok(())
}

#[test]
fn validation_rejects_empty_fields_and_zero_max_sends() -> Result<()> {
    let store = SpineStore::open_in_memory()?;
    expect_validation(store.open_degraded_incident("", "summary", 3, 0));
    expect_validation(store.open_degraded_incident("chan-v", "", 3, 0));
    expect_validation(store.open_degraded_incident("chan-v", "summary", 0, 0));
    assert_eq!(store.list_all()?.len(), 0);

    let row = store.open_degraded_incident("chan-v", "valid", 3, 10)?;
    store.begin_send(&row.id, 11)?;
    store.mark_arrived(&row.id, 12)?;
    expect_validation(store.record_receipt(&row.id, "", "remote-v", 13));
    expect_validation(store.record_receipt(&row.id, "client-v", "", 13));
    let after = row_by_id(&store, &row.id)?;
    assert_eq!(after.outbox_state, OutboxState::Arrived);
    assert!(after.owed);
    Ok(())
}
