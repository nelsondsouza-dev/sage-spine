use serde::{Deserialize, Serialize};

use crate::error::{Result, SpineError};

pub const DEFAULT_MAX_SENDS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentState {
    Open,
    Closed,
}

impl IncidentState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "open" => Ok(Self::Open),
            "closed" => Ok(Self::Closed),
            _ => Err(SpineError::Validation(format!(
                "invalid incident state: {s:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    None,
    Pending,
    Sent,
    Arrived,
    Stale,
    Delivered,
    Abandoned,
}

impl OutboxState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Arrived => "arrived",
            Self::Stale => "stale",
            Self::Delivered => "delivered",
            Self::Abandoned => "abandoned",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "none" => Ok(Self::None),
            "pending" => Ok(Self::Pending),
            "sent" => Ok(Self::Sent),
            "arrived" => Ok(Self::Arrived),
            "stale" => Ok(Self::Stale),
            "delivered" => Ok(Self::Delivered),
            "abandoned" => Ok(Self::Abandoned),
            _ => Err(SpineError::Validation(format!(
                "invalid outbox state: {s:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertEvent {
    Degraded,
    Healthy,
    Send,
    Abandon,
    Arrive,
    Receipt,
    Fail,
    Crash,
    Recover,
}

impl AlertEvent {
    /// Every event in `SpineAlert.tla`, in source order.
    pub const ALL: [Self; 9] = [
        Self::Degraded,
        Self::Healthy,
        Self::Send,
        Self::Abandon,
        Self::Arrive,
        Self::Receipt,
        Self::Fail,
        Self::Crash,
        Self::Recover,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AlertChannelModel {
    pub up: bool,
    pub incident: IncidentState,
    pub outbox: OutboxState,
    pub sends: u32,
    pub max_sends: u32,
    pub owed: bool,
    pub told: u32,
    pub ambiguous: u32,
}

impl AlertChannelModel {
    pub fn new(max_sends: u32) -> Self {
        Self {
            up: true,
            incident: IncidentState::Closed,
            outbox: OutboxState::None,
            sends: 0,
            max_sends: max_sends.max(1),
            owed: false,
            told: 0,
            ambiguous: 0,
        }
    }

    fn reject(event: AlertEvent, reason: &str) -> SpineError {
        SpineError::Validation(format!("invalid alert transition {event:?}: {reason}"))
    }

    /// Apply one event from `SpineAlert.tla`, rejecting the event when its
    /// guard does not hold. A rejected event leaves the model unchanged.
    pub fn step(&mut self, event: AlertEvent) -> Result<()> {
        match event {
            AlertEvent::Degraded => self.on_degraded(event),
            AlertEvent::Healthy => self.on_healthy(event),
            AlertEvent::Send => self.on_send(event),
            AlertEvent::Abandon => self.on_abandon(event),
            AlertEvent::Arrive => self.on_arrive(event),
            AlertEvent::Receipt => self.on_receipt(event),
            AlertEvent::Fail => self.on_fail(event),
            AlertEvent::Crash => self.on_crash(event),
            AlertEvent::Recover => self.on_recover(event),
        }
    }

    fn on_degraded(&mut self, event: AlertEvent) -> Result<()> {
        if self.incident != IncidentState::Closed {
            return Err(Self::reject(event, "incident is not closed"));
        }
        if !matches!(
            self.outbox,
            OutboxState::None | OutboxState::Delivered | OutboxState::Abandoned
        ) {
            return Err(Self::reject(event, "outbox is not settled"));
        }

        self.incident = IncidentState::Open;
        self.outbox = OutboxState::Pending;
        self.sends = 0;
        self.owed = true;
        self.told = 0;
        self.ambiguous = 0;
        Ok(())
    }

    fn on_healthy(&mut self, event: AlertEvent) -> Result<()> {
        if self.incident != IncidentState::Open {
            return Err(Self::reject(event, "incident is not open"));
        }

        self.incident = IncidentState::Closed;
        // `outbox` and `owed` intentionally stay untouched: closing an
        // incident must never cancel a message that is still owed.
        Ok(())
    }

    fn on_send(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is down"));
        }
        if self.outbox != OutboxState::Pending {
            return Err(Self::reject(event, "outbox is not pending"));
        }
        if self.sends >= self.max_sends {
            return Err(Self::reject(event, "send budget is exhausted"));
        }

        self.outbox = OutboxState::Sent;
        self.sends = self.sends.saturating_add(1);
        Ok(())
    }

    fn on_abandon(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is down"));
        }
        if self.outbox != OutboxState::Pending {
            return Err(Self::reject(event, "outbox is not pending"));
        }
        if self.sends < self.max_sends {
            return Err(Self::reject(event, "send budget is not exhausted"));
        }

        self.outbox = OutboxState::Abandoned;
        self.owed = false;
        Ok(())
    }

    fn on_arrive(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is down"));
        }
        if self.outbox != OutboxState::Sent {
            return Err(Self::reject(event, "outbox is not sent"));
        }

        self.outbox = OutboxState::Arrived;
        self.told = self.told.saturating_add(1);
        Ok(())
    }

    fn on_receipt(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is down"));
        }
        if self.outbox != OutboxState::Arrived {
            return Err(Self::reject(event, "outbox is not arrived"));
        }

        self.outbox = OutboxState::Delivered;
        self.owed = false;
        Ok(())
    }

    fn on_fail(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is down"));
        }
        if self.outbox != OutboxState::Sent {
            return Err(Self::reject(event, "outbox is not sent"));
        }

        self.outbox = OutboxState::Pending;
        Ok(())
    }

    fn on_crash(&mut self, event: AlertEvent) -> Result<()> {
        if !self.up {
            return Err(Self::reject(event, "gateway is already down"));
        }

        self.up = false;
        if matches!(self.outbox, OutboxState::Sent | OutboxState::Arrived) {
            self.outbox = OutboxState::Stale;
        }
        Ok(())
    }

    fn on_recover(&mut self, event: AlertEvent) -> Result<()> {
        if self.up {
            return Err(Self::reject(event, "gateway is already up"));
        }

        self.up = true;
        if self.outbox == OutboxState::Stale {
            self.outbox = OutboxState::Pending;
            self.ambiguous = self.ambiguous.saturating_add(1);
        }
        // A delivered or abandoned row is never resent.
        Ok(())
    }

    /// True when [`Self::step`] would accept this event from the current state.
    pub fn can_step(&self, event: AlertEvent) -> bool {
        let mut probe = self.clone();
        probe.step(event).is_ok()
    }

    /// Check every safety/liveness invariant from `SpineAlert.tla` and
    /// `SPEC.md`. All violated invariants are reported together.
    pub fn check_invariants(&self) -> Result<()> {
        let mut violations: Vec<String> = Vec::new();

        if self.owed
            && !matches!(
                self.outbox,
                OutboxState::Pending
                    | OutboxState::Sent
                    | OutboxState::Arrived
                    | OutboxState::Stale
            )
        {
            violations.push(format!(
                "OwedIsDurable: owed message is not durable (outbox = {})",
                self.outbox.as_str()
            ));
        }

        if self.ambiguous == 0 && self.told > 1 {
            violations.push(format!(
                "AtMostOnceOutsideCrash: told = {} without an ambiguous send window",
                self.told
            ));
        }

        if u64::from(self.sends) > u64::from(self.max_sends) + u64::from(self.ambiguous) {
            violations.push(format!(
                "SendsBounded: sends = {} exceeds max_sends + ambiguous = {} + {}",
                self.sends, self.max_sends, self.ambiguous
            ));
        }

        if matches!(self.outbox, OutboxState::Delivered | OutboxState::Abandoned) && self.owed {
            violations.push(format!(
                "EventuallySettled: settled outbox {} is still owed",
                self.outbox.as_str()
            ));
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(SpineError::Validation(format!(
                "alert invariants violated: {}",
                violations.join("; ")
            )))
        }
    }
}

#[cfg(test)]
#[path = "alert_machine_tests.rs"]
mod tests;
