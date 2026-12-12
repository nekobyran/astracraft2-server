//! Fierce hunt family (`death_match_fierce`).
//!
//! `info_death_match_party_config` supplies `win_2` = 40 points as the default
//! victory score and `length_2` = 600 s as the default game length. The existing
//! standard hunt rows keep their 30/900 private-server contract; this module is
//! the separately configured fierce contract. Respawn uses the shared standard
//! 10 s policy because `revive_buff` 1014 only names the buff, not a delay.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::ModeRule;
use std::collections::BTreeMap;

pub const FIERCE_HUNT_TARGET: u16 = 40;
pub const FIERCE_HUNT_SECONDS: f64 = 600.0;
pub const FIERCE_HUNT_RESPAWN_SECONDS: f32 = 10.0;

pub struct FierceHuntMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    scores: BTreeMap<u8, u32>,
    target: u16,
}

impl FierceHuntMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            scores: [(BLUE_TEAM, 0), (RED_TEAM, 0)].into_iter().collect(),
            target: FIERCE_HUNT_TARGET,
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

impl machine::ModeStateMachine for FierceHuntMatch {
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
        let (finish_time, mut tick) = machine::start_tick(now, FIERCE_HUNT_SECONDS);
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
        if let Some(fighter) = self.roster.fighter(guid) {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: crate::arena_infinite::encode_combat_stat(fighter.kills, fighter.deaths),
            });
        }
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
            || !self
                .roster
                .mark_dead(victim, now, FIERCE_HUNT_RESPAWN_SECONDS)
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
            *score = score.saturating_add(1);
        }
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            FIERCE_HUNT_RESPAWN_SECONDS,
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


