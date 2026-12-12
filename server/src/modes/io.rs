//! Single/double IO module-collection family.
//!
//! `info_gameplay_io_const.DEFAULT_CAPACITY` is 100 and `LAST_TIME` is 600 s.
//! `info_match.win_condition` is `拥有最多模块`, so settlement ranks by module
//! value at the end of the battle. Pickup events are keyed by their native id to
//! make retransmissions idempotent.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::{ModeRule, TeamRule};
use std::collections::{BTreeMap, BTreeSet};

pub const IO_CAPACITY: u32 = 100;
pub const IO_LAST_TIME_SECONDS: f64 = 600.0;
pub const IO_RESPAWN_SECONDS: f32 = 10.0;

pub struct IoMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    scores: BTreeMap<u64, u32>,
    pickups: BTreeSet<u64>,
}

impl IoMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            scores: BTreeMap::new(),
            pickups: BTreeSet::new(),
        })
    }

    pub fn modules(&self, guid: u64) -> u32 {
        self.scores.get(&guid).copied().unwrap_or(0)
    }

    fn solo(&self) -> bool {
        matches!(self.rule.team, TeamRule::Solo)
    }

    fn team_modules(&self, team: u8) -> u32 {
        self.roster
            .iter()
            .filter(|(_, fighter)| fighter.team == team)
            .map(|(guid, _)| self.modules(*guid))
            .sum()
    }

    fn show_score(&self) -> ArenaFrame {
        if self.solo() {
            let best = self.scores.values().copied().max().unwrap_or_default();
            score_frame(&[(BLUE_TEAM, best)])
        } else {
            score_frame(&[
                (BLUE_TEAM, self.team_modules(BLUE_TEAM)),
                (RED_TEAM, self.team_modules(RED_TEAM)),
            ])
        }
    }

    pub fn record_module(&mut self, guid: u64, pickup_id: u64, value: u32, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running
            || !self.roster.contains(guid)
            || !self.pickups.insert(pickup_id)
        {
            return tick;
        }
        let score = self.scores.entry(guid).or_default();
        *score = score
            .saturating_add(value.min(IO_CAPACITY))
            .min(IO_CAPACITY);
        tick.frames.push(self.show_score());
        if now >= self.finish_time {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
        tick
    }

    pub fn record_drop(&mut self, guid: u64, value: u32) {
        if let Some(score) = self.scores.get_mut(&guid) {
            *score = score.saturating_sub(value);
        }
    }
}

impl machine::ModeStateMachine for IoMatch {
    fn rule(&self) -> &'static ModeRule {
        self.rule
    }

    fn phase(&self) -> ArenaPhase {
        self.phase
    }

    fn roster(&self) -> &machine::Roster {
        &self.roster
    }

    fn join(&mut self, guid: u64) -> u8 {
        self.scores.entry(guid).or_default();
        self.roster.join_balanced(guid, self.rule)
    }

    fn leave(&mut self, guid: u64) {
        self.roster.leave(guid);
        self.scores.remove(&guid);
    }

    fn start(&mut self, now: f64, _anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        let (finish_time, mut tick) = machine::start_tick(now, IO_LAST_TIME_SECONDS);
        self.finish_time = finish_time;
        tick.frames.push(self.show_score());
        tick
    }

    fn rejoin(&mut self, guid: u64, _anchor: [f32; 3]) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase == ArenaPhase::Prepare {
            return tick;
        }
        tick.frames.push(ArenaFrame {
            to: Some(guid),
            body: crate::arena_infinite::encode_gameplay_state(
                crate::arena_infinite::GAMEPLAY_START_STATE,
                self.finish_time,
                self.start_time,
            ),
        });
        tick.frames.push(self.show_score());
        tick
    }

    fn tick(&mut self, now: f64, _participants: &[ParticipantView]) -> ArenaTick {
        if self.phase != ArenaPhase::Running {
            return ArenaTick::default();
        }
        let mut tick = machine::revive_due_tick(&mut self.roster, now);
        if now >= self.finish_time {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
        tick
    }

    fn record_death(
        &mut self,
        victim: u64,
        killer: u64,
        source: DamageSource,
        now: f64,
    ) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running
            || !self.roster.mark_dead(victim, now, IO_RESPAWN_SECONDS)
        {
            return tick;
        }
        self.roster.record_kill(killer, victim);
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            IO_RESPAWN_SECONDS,
        ));
        tick
    }

    fn settle(&mut self, now: f64) -> ArenaTick {
        if self.phase == ArenaPhase::Ended {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Ended;
        let rank = self.rank_json();
        machine::settle_tick(
            self.rule,
            now,
            self.start_time,
            self.finish_time,
            &rank,
            &self.roster.guids(),
        )
    }

    fn broadcast_frames(&self) -> Vec<ArenaFrame> {
        vec![self.show_score()]
    }

    fn rank_json(&self) -> String {
        if self.solo() {
            return machine::individual_rank_json(&self.roster, &self.scores);
        }
        let scores: BTreeMap<u8, u32> = [
            (BLUE_TEAM, self.team_modules(BLUE_TEAM)),
            (RED_TEAM, self.team_modules(RED_TEAM)),
        ]
        .into_iter()
        .collect();
        machine::team_rank_json(&self.roster, &scores)
    }
}


