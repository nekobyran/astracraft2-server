//! Rogue hunt family (`rogue_match`).
//!
//! `info_rogue_match_const` supplies `POINT_KILL` 4, `ROBOT_REVIVE_INTERVAL` 8 s,
//! and the 60-point / seven-minute contract documented by
//! `ROUGE_MATCH_INTRODUCE` (`ENERGY_STORM_START_TIME` 360 s plus the final storm).

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::ModeRule;
use std::collections::BTreeMap;

pub const ROGUE_POINT_KILL: u32 = 4;
pub const ROGUE_TARGET_POINTS: u16 = 60;
pub const ROGUE_SECONDS: f64 = 420.0;
pub const ROGUE_REVIVE_SECONDS: f32 = 8.0;

pub struct RogueMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    scores: BTreeMap<u8, u32>,
    target: u16,
}

impl RogueMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            scores: [(BLUE_TEAM, 0), (RED_TEAM, 0)].into_iter().collect(),
            target: ROGUE_TARGET_POINTS,
        })
    }

    pub fn score(&self, team: u8) -> u32 {
        self.scores.get(&team).copied().unwrap_or(0)
    }

    fn show_score(&self) -> ArenaFrame {
        score_frame(&[
            (BLUE_TEAM, self.score(BLUE_TEAM)),
            (RED_TEAM, self.score(RED_TEAM)),
        ])
    }
}

impl machine::ModeStateMachine for RogueMatch {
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
        self.roster.join_balanced(guid, self.rule)
    }

    fn leave(&mut self, guid: u64) {
        self.roster.leave(guid);
    }

    fn start(&mut self, now: f64, _anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        let (finish_time, mut tick) = machine::start_tick(now, ROGUE_SECONDS);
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
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        for guid in self.roster.revive_due(now) {
            let mut revived = machine::revive_tick(guid);
            tick.frames.append(&mut revived.frames);
            tick.revivals.append(&mut revived.revivals);
        }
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
            || !self.roster.mark_dead(victim, now, ROGUE_REVIVE_SECONDS)
        {
            return tick;
        }
        let killer_team = self.roster.team(killer);
        let victim_team = self.roster.team(victim);
        self.roster.record_kill(killer, victim);
        if killer != victim
            && let Some(team) = killer_team
            && Some(team) != victim_team
        {
            let score = self.scores.entry(team).or_default();
            *score = score.saturating_add(ROGUE_POINT_KILL);
        }
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            ROGUE_REVIVE_SECONDS,
        ));
        tick.frames.push(self.show_score());
        if self.score(BLUE_TEAM) >= u32::from(self.target)
            || self.score(RED_TEAM) >= u32::from(self.target)
        {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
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
        machine::team_rank_json(&self.roster, &self.scores)
    }
}


