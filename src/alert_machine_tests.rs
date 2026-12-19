use super::*;
use std::collections::{HashSet, VecDeque};

const OUTBOX_STATES: [OutboxState; 7] = [
    OutboxState::None,
    OutboxState::Pending,
    OutboxState::Sent,
    OutboxState::Arrived,
    OutboxState::Stale,
    OutboxState::Delivered,
    OutboxState::Abandoned,
];

macro_rules! model {
    ($up:expr, $incident:expr, $outbox:expr, $sends:expr, $max_sends:expr, $owed:expr, $told:expr, $ambiguous:expr $(,)?) => {
        AlertChannelModel {
            up: $up,
            incident: $incident,
            outbox: $outbox,
            sends: $sends,
            max_sends: $max_sends,
            owed: $owed,
            told: $told,
            ambiguous: $ambiguous,
        }
    };
}

fn apply(state: &AlertChannelModel, event: AlertEvent) -> AlertChannelModel {
    let mut next = state.clone();
    if let Err(err) = next.step(event) {
        panic!("expected {event:?} to succeed from {state:?}: {err}");
    }
    next
}

fn assert_rejected(state: &AlertChannelModel, event: AlertEvent) {
    assert!(
        !state.can_step(event),
        "{event:?} should be disabled from {state:?}"
    );
    let mut stepped = state.clone();
    assert!(
        stepped.step(event).is_err(),
        "{event:?} should fail from {state:?}"
    );
    assert_eq!(stepped, *state, "rejected {event:?} mutated the state");
}

#[test]
fn initial_state_is_valid() {
    let state = AlertChannelModel::new(DEFAULT_MAX_SENDS);
    assert_eq!(state.max_sends, DEFAULT_MAX_SENDS);
    assert!(state.up);
    assert_eq!(state.incident, IncidentState::Closed);
    assert_eq!(state.outbox, OutboxState::None);
    assert_eq!(state.sends, 0);
    assert!(!state.owed);
    assert_eq!(state.told, 0);
    assert_eq!(state.ambiguous, 0);
    assert!(state.check_invariants().is_ok());
}

#[test]
fn degraded_only_from_settled_closed_incident() {
    for outbox in OUTBOX_STATES {
        let closed = model!(true, IncidentState::Closed, outbox, 2, 3, false, 1, 1);
        if matches!(
            outbox,
            OutboxState::None | OutboxState::Delivered | OutboxState::Abandoned
        ) {
            let next = apply(&closed, AlertEvent::Degraded);
            assert_eq!(
                next,
                model!(
                    true,
                    IncidentState::Open,
                    OutboxState::Pending,
                    0,
                    3,
                    true,
                    0,
                    0
                ),
                "Degraded must reset sends/told/ambiguous from {outbox:?}"
            );
        } else {
            assert_rejected(&closed, AlertEvent::Degraded);
        }

        let open = model!(true, IncidentState::Open, outbox, 0, 3, false, 0, 0);
        assert_rejected(&open, AlertEvent::Degraded);
    }
}

#[test]
fn healthy_closes_without_clearing_outbox_or_owed() {
    for outbox in OUTBOX_STATES {
        for owed in [false, true] {
            let state = model!(true, IncidentState::Open, outbox, 2, 3, owed, 1, 1);
            let next = apply(&state, AlertEvent::Healthy);
            assert_eq!(
                next,
                model!(true, IncidentState::Closed, outbox, 2, 3, owed, 1, 1),
                "Healthy must only close the incident for outbox {outbox:?}"
            );
        }
    }

    let closed = model!(
        true,
        IncidentState::Closed,
        OutboxState::Pending,
        0,
        3,
        false,
        0,
        0,
    );
    assert_rejected(&closed, AlertEvent::Healthy);
}

#[test]
fn send_requires_up_pending_and_budget() {
    let ready = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        1,
        3,
        true,
        0,
        0,
    );
    assert_eq!(
        apply(&ready, AlertEvent::Send),
        model!(
            true,
            IncidentState::Open,
            OutboxState::Sent,
            2,
            3,
            true,
            0,
            0
        )
    );

    let exhausted = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        3,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&exhausted, AlertEvent::Send);

    let down = model!(
        false,
        IncidentState::Open,
        OutboxState::Pending,
        0,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&down, AlertEvent::Send);

    for outbox in OUTBOX_STATES {
        if outbox == OutboxState::Pending {
            continue;
        }
        let wrong = model!(true, IncidentState::Open, outbox, 0, 3, false, 0, 0);
        assert_rejected(&wrong, AlertEvent::Send);
    }
}

#[test]
fn abandon_requires_up_pending_and_exhausted_budget() {
    let exhausted = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        3,
        3,
        true,
        1,
        1,
    );
    assert_eq!(
        apply(&exhausted, AlertEvent::Abandon),
        model!(
            true,
            IncidentState::Open,
            OutboxState::Abandoned,
            3,
            3,
            false,
            1,
            1
        )
    );

    let still_has_sends = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        2,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&still_has_sends, AlertEvent::Abandon);

    let down = model!(
        false,
        IncidentState::Open,
        OutboxState::Pending,
        3,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&down, AlertEvent::Abandon);

    let wrong = model!(
        true,
        IncidentState::Open,
        OutboxState::Sent,
        3,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&wrong, AlertEvent::Abandon);
}

#[test]
fn arrive_and_receipt_advance_delivery() {
    let sent = model!(
        true,
        IncidentState::Open,
        OutboxState::Sent,
        1,
        3,
        true,
        0,
        0,
    );
    let arrived = apply(&sent, AlertEvent::Arrive);
    assert_eq!(
        arrived,
        model!(
            true,
            IncidentState::Open,
            OutboxState::Arrived,
            1,
            3,
            true,
            1,
            0
        )
    );

    let delivered = apply(&arrived, AlertEvent::Receipt);
    assert_eq!(
        delivered,
        model!(
            true,
            IncidentState::Open,
            OutboxState::Delivered,
            1,
            3,
            false,
            1,
            0
        )
    );

    let down = model!(
        false,
        IncidentState::Open,
        OutboxState::Sent,
        1,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&down, AlertEvent::Arrive);

    for outbox in OUTBOX_STATES {
        if outbox != OutboxState::Sent {
            let state = model!(true, IncidentState::Open, outbox, 1, 3, false, 0, 0);
            assert_rejected(&state, AlertEvent::Arrive);
        }
        if outbox != OutboxState::Arrived {
            let state = model!(true, IncidentState::Open, outbox, 1, 3, false, 0, 0);
            assert_rejected(&state, AlertEvent::Receipt);
        }
    }
}

#[test]
fn fail_returns_sent_to_pending_without_new_send() {
    let sent = model!(
        true,
        IncidentState::Open,
        OutboxState::Sent,
        2,
        3,
        true,
        1,
        1,
    );
    assert_eq!(
        apply(&sent, AlertEvent::Fail),
        model!(
            true,
            IncidentState::Open,
            OutboxState::Pending,
            2,
            3,
            true,
            1,
            1
        )
    );

    let down = model!(
        false,
        IncidentState::Open,
        OutboxState::Sent,
        2,
        3,
        true,
        0,
        0,
    );
    assert_rejected(&down, AlertEvent::Fail);

    let wrong = model!(
        true,
        IncidentState::Open,
        OutboxState::Arrived,
        2,
        3,
        true,
        1,
        0,
    );
    assert_rejected(&wrong, AlertEvent::Fail);
}

#[test]
fn crash_marks_only_inflight_rows_stale() {
    for outbox in OUTBOX_STATES {
        let state = model!(true, IncidentState::Open, outbox, 1, 3, false, 1, 0);
        let next = apply(&state, AlertEvent::Crash);
        let expected_outbox = if matches!(outbox, OutboxState::Sent | OutboxState::Arrived) {
            OutboxState::Stale
        } else {
            outbox
        };
        assert_eq!(
            next,
            model!(
                false,
                IncidentState::Open,
                expected_outbox,
                1,
                3,
                false,
                1,
                0
            ),
            "Crash from {outbox:?}"
        );
    }

    let down = model!(
        false,
        IncidentState::Closed,
        OutboxState::Pending,
        0,
        3,
        false,
        0,
        0,
    );
    assert_rejected(&down, AlertEvent::Crash);
}

#[test]
fn recover_resends_only_stale_and_never_delivered() {
    for outbox in OUTBOX_STATES {
        let state = model!(false, IncidentState::Open, outbox, 2, 3, true, 1, 1);
        let next = apply(&state, AlertEvent::Recover);
        let (expected_outbox, expected_ambiguous) = if outbox == OutboxState::Stale {
            (OutboxState::Pending, 2)
        } else {
            (outbox, 1)
        };
        assert_eq!(
            next,
            model!(
                true,
                IncidentState::Open,
                expected_outbox,
                2,
                3,
                true,
                1,
                expected_ambiguous
            ),
            "Recover from {outbox:?}"
        );
    }

    let up = model!(
        true,
        IncidentState::Open,
        OutboxState::Stale,
        2,
        3,
        true,
        0,
        1,
    );
    assert_rejected(&up, AlertEvent::Recover);
}

#[test]
fn can_step_matches_step_on_every_state() {
    for max_sends in [1_u32, 2, 3] {
        for up in [false, true] {
            for incident in [IncidentState::Closed, IncidentState::Open] {
                for outbox in OUTBOX_STATES {
                    for sends in 0..=max_sends.saturating_add(1) {
                        for owed in [false, true] {
                            for told in 0..=2 {
                                for ambiguous in 0..=2 {
                                    let state = model!(
                                        up, incident, outbox, sends, max_sends, owed, told,
                                        ambiguous,
                                    );
                                    for event in AlertEvent::ALL {
                                        let mut stepped = state.clone();
                                        let result = stepped.step(event);
                                        assert_eq!(
                                            state.can_step(event),
                                            result.is_ok(),
                                            "can_step/step disagree for {event:?} from {state:?}"
                                        );
                                        if result.is_err() {
                                            assert_eq!(
                                                stepped, state,
                                                "rejected {event:?} mutated state"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn check_invariants_reports_each_violation() {
    let not_durable = model!(
        true,
        IncidentState::Open,
        OutboxState::None,
        0,
        3,
        true,
        0,
        0,
    );
    let durable_err = not_durable.check_invariants();
    assert!(durable_err.is_err());
    if let Err(err) = durable_err {
        assert!(err.to_string().contains("OwedIsDurable"));
    }

    let repeats = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        0,
        3,
        false,
        2,
        0,
    );
    let repeats_err = repeats.check_invariants();
    assert!(repeats_err.is_err());
    if let Err(err) = repeats_err {
        assert!(err.to_string().contains("AtMostOnceOutsideCrash"));
    }

    let over_sent = model!(
        true,
        IncidentState::Open,
        OutboxState::Pending,
        5,
        3,
        false,
        0,
        1,
    );
    let over_sent_err = over_sent.check_invariants();
    assert!(over_sent_err.is_err());
    if let Err(err) = over_sent_err {
        assert!(err.to_string().contains("SendsBounded"));
    }

    let unsettled = model!(
        true,
        IncidentState::Open,
        OutboxState::Delivered,
        1,
        3,
        true,
        1,
        0,
    );
    let unsettled_err = unsettled.check_invariants();
    assert!(unsettled_err.is_err());
    if let Err(err) = unsettled_err {
        let text = err.to_string();
        assert!(text.contains("OwedIsDurable"));
        assert!(text.contains("EventuallySettled"));
    }
}

fn bfs_reachable(max_sends: u32) -> HashSet<AlertChannelModel> {
    // `SpineAlert.tla` bounds `MaxCrashes`/`MaxOpens`; the Rust model has
    // no crash counter, and a repeated mid-flight crash/recover cycle can
    // grow `sends`, `told`, and `ambiguous` without bound. This bounded
    // BFS therefore explores every distinct state reachable within a
    // generous depth, which covers many full crash/recover cycles.
    const MAX_BFS_DEPTH: u32 = 40;

    let start = AlertChannelModel::new(max_sends);
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start.clone());
    queue.push_back((start, 0));

    while let Some((state, depth)) = queue.pop_front() {
        if depth >= MAX_BFS_DEPTH {
            continue;
        }
        assert!(
            state.check_invariants().is_ok(),
            "invariant failed on reachable state {state:?}: {:?}",
            state.check_invariants()
        );

        for event in AlertEvent::ALL {
            if state.can_step(event) {
                let mut next = state.clone();
                if let Err(err) = next.step(event) {
                    panic!("can_step accepted {event:?} but step failed from {state:?}: {err}");
                }
                assert!(
                    next.check_invariants().is_ok(),
                    "invariant failed after {event:?} from {state:?}: {:?}",
                    next.check_invariants()
                );
                if visited.insert(next.clone()) {
                    queue.push_back((next, depth + 1));
                }
            } else {
                let mut unchanged = state.clone();
                assert!(
                    unchanged.step(event).is_err(),
                    "can_step rejected {event:?} but step succeeded from {state:?}"
                );
                assert_eq!(unchanged, state, "rejected {event:?} mutated the state");
            }
        }
    }

    visited
}

fn run_events(mut state: AlertChannelModel, events: &[AlertEvent]) -> AlertChannelModel {
    for &event in events {
        if let Err(err) = state.step(event) {
            panic!("expected {event:?} to succeed from {state:?}: {err}");
        }
        assert!(
            state.check_invariants().is_ok(),
            "invariant failed after {event:?}: {:?}",
            state.check_invariants()
        );
    }
    state
}

#[test]
fn exhaustive_bfs_max_sends_2() {
    let visited = bfs_reachable(2);
    assert!(
        visited.len() > 20,
        "BFS should explore a meaningful state space, found {}",
        visited.len()
    );
    assert!(
        visited.len() < 10_000,
        "BFS bound exceeded: {} states",
        visited.len()
    );
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Delivered));
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Abandoned));
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Stale));
    assert!(visited.iter().any(|s| s.ambiguous > 0));
}

#[test]
fn exhaustive_bfs_max_sends_3() {
    let visited = bfs_reachable(3);
    assert!(
        visited.len() > 20,
        "BFS should explore a meaningful state space, found {}",
        visited.len()
    );
    assert!(
        visited.len() < 10_000,
        "BFS bound exceeded: {} states",
        visited.len()
    );
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Delivered));
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Abandoned));
    assert!(visited.iter().any(|s| s.outbox == OutboxState::Stale));
    assert!(visited.iter().any(|s| s.ambiguous > 0));
}

#[test]
fn crash_recover_cycle_still_reaches_delivery() {
    for max_sends in [2_u32, 3] {
        let closed = run_events(
            AlertChannelModel::new(max_sends),
            &[
                AlertEvent::Degraded,
                AlertEvent::Send,
                AlertEvent::Arrive,
                AlertEvent::Crash,
                AlertEvent::Recover,
                AlertEvent::Send,
                AlertEvent::Arrive,
                AlertEvent::Receipt,
            ],
        );
        assert_eq!(closed.outbox, OutboxState::Delivered);
        assert!(!closed.owed);
        assert_eq!(closed.told, 2);
        assert_eq!(closed.ambiguous, 1);
        assert_eq!(closed.sends, 2);
        assert!(closed.up);
    }
}

#[test]
fn repeated_failures_are_abandoned_when_budget_is_exhausted() {
    for max_sends in [2_u32, 3] {
        let mut events = vec![AlertEvent::Degraded];
        for _ in 0..max_sends {
            events.push(AlertEvent::Send);
            events.push(AlertEvent::Fail);
        }
        events.push(AlertEvent::Abandon);

        let settled = run_events(AlertChannelModel::new(max_sends), &events);
        assert_eq!(settled.outbox, OutboxState::Abandoned);
        assert!(!settled.owed);
        assert_eq!(settled.sends, max_sends);
        assert_eq!(settled.told, 0);
        assert_eq!(settled.ambiguous, 0);
    }
}
