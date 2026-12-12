//! Storm/parkour survival family (`run`, `run_party`, `run_team`, `run_three`).
//!
//! `info_match.win_condition` is `存活到最后`; `info_gameplay_survive_*` has no
//! battle-end timer, so the state machine settles on the last living player (or
//! last living team) after at least one elimination. No revive is applied.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::{ModeRule, TeamRule};

pub struct SurviveMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    eliminated: Vec<u64>,
    deaths: u32,
}

impl SurviveMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            eliminated: Vec::new(),
            deaths: 0,
        })
    }

    fn team_mode(&self) -> bool {
        !matches!(self.rule.team, TeamRule::Solo)
    }

    fn should_end(&self) -> bool {
        if self.deaths == 0 || self.roster.len() < 2 {
            return false;
        }
        if self.team_mode() {
            self.roster.alive_team_count() <= 1
        } else {
            self.roster.alive_count() <= 1
        }
    }

    fn show_alive(&self) -> ArenaFrame {
        if self.team_mode() {
            let blue = self
                .roster
                .iter()
                .filter(|(_, fighter)| fighter.team == BLUE_TEAM && fighter.alive)
                .count() as u32;
            let red = self
                .roster
                .iter()
                .filter(|(_, fighter)| fighter.team == RED_TEAM && fighter.alive)
                .count() as u32;
            score_frame(&[(BLUE_TEAM, blue), (RED_TEAM, red)])
        } else {
            score_frame(&[(0, self.roster.alive_count() as u32)])
        }
    }
}

impl machine::ModeStateMachine for SurviveMatch {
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
        self.eliminated.retain(|eliminated| *eliminated != guid);
    }

    fn start(&mut self, now: f64, _anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        let (_, mut tick) = machine::start_tick(now, 0.0);
        tick.frames.push(self.show_alive());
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
                0.0,
                self.start_time,
            ),
        });
        tick.frames.push(self.show_alive());
        tick
    }

    fn tick(&mut self, _now: f64, _participants: &[ParticipantView]) -> ArenaTick {
        ArenaTick::default()
    }

    fn record_death(
        &mut self,
        victim: u64,
        killer: u64,
        source: DamageSource,
        now: f64,
    ) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running || !self.roster.mark_dead(victim, now, 0.0) {
            return tick;
        }
        self.deaths = self.deaths.saturating_add(1);
        self.eliminated.push(victim);
        self.roster.record_kill(killer, victim);
        tick.frames
            .extend(machine::death_frames(&self.roster, victim, source, 0.0));
        tick.frames.push(self.show_alive());
        if self.should_end() {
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
            0.0,
            &rank,
            &self.roster.guids(),
        )
    }

    fn broadcast_frames(&self) -> Vec<ArenaFrame> {
        vec![self.show_alive()]
    }

    fn rank_json(&self) -> String {
        let mut rows: Vec<_> = self
            .roster
            .guids()
            .into_iter()
            .map(|guid| {
                let elimination = self
                    .eliminated
                    .iter()
                    .position(|eliminated| *eliminated == guid);
                (guid, elimination)
            })
            .collect();
        rows.sort_by(|left, right| {
            right
                .1
                .unwrap_or(usize::MAX)
                .cmp(&left.1.unwrap_or(usize::MAX))
                .then(left.0.cmp(&right.0))
        });
        let rows: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, (guid, elimination))| {
                serde_json::json!({
                    "team_id": self.roster.team(guid).unwrap_or(0),
                    "team_leader": guid,
                    "rank": index + 1,
                    "eliminated": elimination.is_some(),
                    "guids": [guid],
                    "score": self.roster.len().saturating_sub(index) as u32,
                    "progress": self.roster.len().saturating_sub(index) as u32,
                    "extra_data": "{}",
                })
            })
            .collect();
        serde_json::Value::Array(rows).to_string()
    }
}


