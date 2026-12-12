//! Two-player 1201 private rounds, driven by real room HitOutcome batches.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use crate::arena::HitOutcome;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Contestant {
    pub guid: u64,
    pub blueprint_id: u32,
    pub dealt_hp: u64,
    pub kills: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SeatProfile {
    pub guid: u64,
    pub name: String,
    pub head: i32,
    pub frame: i32,
    pub title: u32,
    pub blueprint: crate::trial_messages::StaticBlueprintData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ObservedResult {
    pub contestants: [Contestant; 2],
    pub defeated: Vec<u64>,
    /// Some only when one actual opponent is the unambiguous fatal owner.
    pub winner: Option<u64>,
    /// HP changes whose owner was not established by the settlement path.
    pub unattributed_hp: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ObservationState {
    Preparing(Option<Instant>),
    Running,
    Complete(ObservedResult),
    Ended,
    /// Earlier actual damage happened without an exact, stable two-player roster.
    Incomplete,
}

#[derive(Clone, Debug)]
pub(crate) struct SettledHit {
    target: u64,
    attacker: Option<u64>,
    hp: u16,
    fatal_core: bool,
}

impl SettledHit {
    /// A confirmed scene death (including Game3026) carries no HP delta.
    pub(super) fn scene_death(target: u64) -> Self {
        Self {
            target,
            attacker: None,
            hp: 0,
            fatal_core: true,
        }
    }

    /// The attribution flag is the same direct-source check or queued-blast
    /// ownership already used by the settlement's own energy accounting.
    pub(crate) fn from_outcome(hit: &HitOutcome, attributed: bool) -> Option<Self> {
        let hp = if hit.shield.is_none() {
            hit.before_hp.saturating_sub(hit.after_hp)
        } else {
            0
        };
        let fatal_core =
            hit.core_broken || (hit.broken && crate::arena::combat::is_core(hit.block_type));
        if hp == 0 && !fatal_core {
            return None;
        }
        Some(Self {
            target: hit.target,
            attacker: (attributed && hit.damage_attacker != 0).then_some(hit.damage_attacker),
            hp,
            fatal_core,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PkRoundObservation {
    pub state: ObservationState,
    pub step: u8,
    pub victories: BTreeMap<u64, Vec<u32>>,
    pub transition_at: Option<Instant>,
    pub battle_until: Option<Instant>,
    seats: Option<[Contestant; 2]>,
    unattributed_hp: u64,
    profiles: Option<[SeatProfile; 2]>,
    recent: BTreeMap<u64, VecDeque<(Instant, u16)>>,
    peak_damage_1s: BTreeMap<u64, u32>,
}

impl Default for PkRoundObservation {
    fn default() -> Self {
        Self {
            state: ObservationState::Preparing(None),
            step: 1,
            victories: BTreeMap::new(),
            transition_at: None,
            battle_until: None,
            seats: None,
            unattributed_hp: 0,
            profiles: None,
            recent: BTreeMap::new(),
            peak_damage_1s: BTreeMap::new(),
        }
    }
}

impl PkRoundObservation {
    pub(crate) fn prepare(&mut self, now: Instant) -> bool {
        if !matches!(&self.state, ObservationState::Preparing(None)) {
            return false;
        }
        self.state = ObservationState::Preparing(Some(now + Duration::from_secs(12)));
        true
    }

    pub(crate) fn begin(&mut self, mut profiles: Vec<SeatProfile>, now: Instant) -> bool {
        if !matches!(&self.state, ObservationState::Preparing(Some(deadline)) if now >= *deadline) {
            return false;
        }
        profiles.sort_unstable_by_key(|profile| profile.guid);
        let Ok(profiles): Result<[SeatProfile; 2], _> = profiles.try_into() else {
            return false;
        };
        if profiles[0].guid == 0 || profiles[0].guid == profiles[1].guid {
            return false;
        }
        self.seats = Some(std::array::from_fn(|i| Contestant {
            guid: profiles[i].guid,
            blueprint_id: profiles[i].blueprint.id,
            dealt_hp: 0,
            kills: 0,
        }));
        self.profiles = Some(profiles);
        self.state = ObservationState::Running;
        self.battle_until = Some(now + Duration::from_secs(120));
        true
    }

    pub(crate) fn profiles(&self) -> Option<&[SeatProfile; 2]> {
        self.profiles.as_ref()
    }

    pub(crate) fn peak_damage(&self, guid: u64) -> u32 {
        self.peak_damage_1s.get(&guid).copied().unwrap_or(0)
    }

    pub(crate) fn damage_allowed(&self) -> bool {
        matches!(&self.state, ObservationState::Running)
    }

    pub(crate) fn invalidate(&mut self) {
        self.state = ObservationState::Incomplete;
    }

    pub(crate) fn record_result(&mut self, result: &ObservedResult, now: Instant) -> bool {
        if !matches!(&self.state, ObservationState::Complete(_)) || self.transition_at.is_some() {
            return false;
        }
        if let Some(winner) = result.winner {
            let Some(seat) = result.contestants.iter().find(|seat| seat.guid == winner) else {
                self.invalidate();
                return false;
            };
            self.victories
                .entry(winner)
                .or_default()
                .push(seat.blueprint_id);
        }
        self.transition_at = Some(now + Duration::from_secs(9));
        self.battle_until = None;
        true
    }

    pub(crate) fn match_finished(&self) -> bool {
        self.step >= 3 || self.victories.values().any(|ids| ids.len() >= 2)
    }

    pub(crate) fn next_round(&self) -> Option<Self> {
        if !matches!(&self.state, ObservationState::Complete(_)) || self.match_finished() {
            return None;
        }
        Some(Self {
            step: self.step + 1,
            victories: self.victories.clone(),
            ..Self::default()
        })
    }

    /// A timeout is a private-server draw. It never creates a death or kill.
    pub(crate) fn timeout(&mut self, now: Instant) -> Option<ObservedResult> {
        if !matches!(&self.state, ObservationState::Running)
            || self.battle_until.is_none_or(|deadline| now < deadline)
        {
            return None;
        }
        let result = ObservedResult {
            contestants: self.seats.clone()?,
            defeated: Vec::new(),
            winner: None,
            unattributed_hp: self.unattributed_hp,
        };
        self.state = ObservationState::Complete(result.clone());
        Some(result)
    }

    /// The roster is sampled from entered combat members at the first real hit
    /// and rechecked on every subsequent batch. It never fills missing seats.
    pub(crate) fn observe(
        &mut self,
        mut roster: Vec<(u64, u32)>,
        hits: Vec<SettledHit>,
        now: Instant,
    ) {
        if hits.is_empty() || !matches!(&self.state, ObservationState::Running) {
            return;
        }
        roster.sort_unstable_by_key(|seat| seat.0);
        if roster.len() != 2 || roster[0].0 == 0 || roster[0].0 == roster[1].0 {
            self.state = ObservationState::Incomplete;
            return;
        }
        let Some(seats) = self.seats.as_mut() else {
            self.state = ObservationState::Incomplete;
            return;
        };
        if seats
            .iter()
            .zip(&roster)
            .any(|(seat, current)| (seat.guid, seat.blueprint_id) != *current)
        {
            self.state = ObservationState::Incomplete;
            return;
        }
        let mut fatalities = BTreeMap::<u64, BTreeSet<Option<u64>>>::new();
        for hit in hits {
            if !seats.iter().any(|seat| seat.guid == hit.target) {
                continue;
            }
            let owner = hit
                .attacker
                .filter(|owner| *owner != hit.target)
                .filter(|owner| seats.iter().any(|seat| seat.guid == *owner));
            if hit.hp != 0 {
                if let Some(attacker) = owner {
                    if let Some(seat) = seats.iter_mut().find(|seat| seat.guid == attacker) {
                        seat.dealt_hp += u64::from(hit.hp);
                        let window = self.recent.entry(attacker).or_default();
                        while window.front().is_some_and(|(at, _)| {
                            now.saturating_duration_since(*at) >= Duration::from_secs(1)
                        }) {
                            window.pop_front();
                        }
                        window.push_back((now, hit.hp));
                        let current = window.iter().map(|(_, hp)| u32::from(*hp)).sum::<u32>();
                        let peak = self.peak_damage_1s.entry(attacker).or_default();
                        *peak = (*peak).max(current);
                    }
                } else {
                    self.unattributed_hp += u64::from(hit.hp);
                }
            }
            if hit.fatal_core {
                fatalities.entry(hit.target).or_default().insert(owner);
            }
        }
        if fatalities.is_empty() {
            return;
        }
        for owners in fatalities.values() {
            if owners.len() == 1
                && let Some(Some(owner)) = owners.first()
                && let Some(seat) = seats.iter_mut().find(|seat| seat.guid == *owner)
            {
                seat.kills += 1;
            }
        }
        let defeated = fatalities.keys().copied().collect::<Vec<_>>();
        // Private rule: the sole survivor wins. Self-destruction or an
        // unowned hazard never awards the surviving player a kill or damage.
        let winner = seats
            .iter()
            .find(|seat| !fatalities.contains_key(&seat.guid))
            .map(|seat| seat.guid);
        self.state = ObservationState::Complete(ObservedResult {
            contestants: seats.clone(),
            defeated,
            winner,
            unattributed_hp: self.unattributed_hp,
        });
    }
}
