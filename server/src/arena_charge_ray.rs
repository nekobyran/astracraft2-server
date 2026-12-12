//! A candidate phase decision for the 3704010 railgun.
//!
//! The caller starts a session only after the existing skill, ammunition and
//! cooldown checks accept it. The timing is supplied by the caller: five
//! archived observer sessions show ten pulses around 100 ms apart, but do not
//! establish a general native timing or who originated the actions.
//!
//! This module creates no wire frames. Its single-use ray claims are consumed
//! by the companion hit module, and its actions use the existing encoder. The
//! caller must choose one action source so client relays and this candidate
//! cannot dispatch or settle the same ray twice.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChargeRayPhase {
    Pulse(u32),
    Final,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChargeRayAction {
    pub action_type: &'static str,
    pub session: u32,
    phase: Option<ChargeRayPhase>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChargeRayFinish {
    pub disable: ChargeRayAction,
    pub release: Option<ChargeRayAction>,
}

/// State for a single accepted activation of one owned railgun block.
/// Store it under the room member and block identity, not as a global session.
pub(crate) struct ChargeRay {
    session: u32,
    interval: Duration,
    pulse_count: u32,
    next_pulse: u32,
    claimed_pulse: Option<u32>,
    release_pending: bool,
    finished: bool,
}

impl ChargeRay {
    /// The caller supplies the action session and an explicit compatibility
    /// timeline. `enable_laser` is an action name, not the Game1027 laser path.
    pub(crate) fn begin(
        session: u32,
        interval: Duration,
        pulse_count: u32,
    ) -> Option<(Self, [ChargeRayAction; 2])> {
        if interval.is_zero() || pulse_count == 0 {
            return None;
        }
        let charge = Self {
            session,
            interval,
            pulse_count,
            next_pulse: 0,
            claimed_pulse: None,
            release_pending: false,
            finished: false,
        };
        let start = [
            charge.action("enable_laser", None),
            charge.action("sound_370401002", None),
        ];
        Some((charge, start))
    }

    /// Poll with time elapsed since this activation. At most one pulse is
    /// returned per call. Missed earlier slots are skipped rather than replayed
    /// in a burst; the caller must use a monotonic room clock.
    pub(crate) fn poll(&mut self, elapsed: Duration) -> Option<ChargeRayAction> {
        if self.finished || self.next_pulse == self.pulse_count {
            return None;
        }
        let due = (elapsed.as_nanos() / self.interval.as_nanos())
            .min(u128::from(self.pulse_count - 1)) as u32;
        if due < self.next_pulse {
            return None;
        }
        self.next_pulse = due + 1;
        Some(self.action("raycast_emit_3704010_1", Some(ChargeRayPhase::Pulse(due))))
    }

    /// After the final pulse, end the presentation once. `can_submit_ray`
    /// must reflect current room, owner, block and muzzle validation. A denied
    /// or cancelled activation never gains a later release. This is the
    /// terminal ray decision, not a claim that a button-up fires the weapon.
    pub(crate) fn finish(&mut self, can_submit_ray: bool) -> Option<ChargeRayFinish> {
        if self.finished || self.next_pulse != self.pulse_count {
            return None;
        }
        self.finished = true;
        self.release_pending = can_submit_ray;
        Some(ChargeRayFinish {
            disable: self.action("disable_laser", None),
            release: can_submit_ray
                .then(|| self.action("raycast_emit_3704010_2", Some(ChargeRayPhase::Final))),
        })
    }

    /// Stop an active phase without issuing the terminal ray.
    pub(crate) fn cancel(&mut self) -> Option<ChargeRayAction> {
        if self.finished {
            self.release_pending = false;
            return None;
        }
        self.finished = true;
        Some(self.action("disable_laser", None))
    }

    /// Consume the current pulse or final ray once. Call before advancing to
    /// the next pulse or finishing the activation; older pulses are invalid.
    pub(super) fn claim_ray(&mut self, action: &ChargeRayAction) -> Option<ChargeRayPhase> {
        if action.session != self.session {
            return None;
        }
        match action.phase? {
            ChargeRayPhase::Pulse(index)
                if !self.finished
                    && action.action_type == "raycast_emit_3704010_1"
                    && self.next_pulse.checked_sub(1) == Some(index)
                    && self.claimed_pulse != Some(index) =>
            {
                self.claimed_pulse = Some(index);
                Some(ChargeRayPhase::Pulse(index))
            }
            ChargeRayPhase::Final
                if self.finished
                    && self.release_pending
                    && action.action_type == "raycast_emit_3704010_2" =>
            {
                self.release_pending = false;
                Some(ChargeRayPhase::Final)
            }
            _ => None,
        }
    }

    fn action(&self, action_type: &'static str, phase: Option<ChargeRayPhase>) -> ChargeRayAction {
        ChargeRayAction {
            action_type,
            session: self.session,
            phase,
        }
    }
}


