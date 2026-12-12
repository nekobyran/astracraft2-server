//! Multi-tower energy family (605-610).
//!
//! `info_scene` row 200 declares exactly three tower keys in
//! `energy_tower_model_id` (`A`, `B`, `C`, all model 100006). The score target is
//! `info_match.win_condition` 占领进度达到100%; `info_energy_room_config`
//! supplies the standard revive delay 5 and contend-speed multiplier 1.0.
//! Tower positions are not in the static table, so their three anchors are an
//! explicitly labelled private-server policy around the scene entrance.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, inside_radius, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::arena_messages;
use crate::identity::modes::registry::ModeRule;
use std::collections::BTreeMap;

pub const MULTI_TOWER_KEYS: [&str; 3] = ["A", "B", "C"];
pub const MULTI_TOWER_TARGET: f32 = 100.0;
pub const MULTI_TOWER_RADIUS: f32 = 35.0;
pub const MULTI_TOWER_CAPTURE_RATE: f32 = 10.0;
pub const MULTI_TOWER_BATTLE_SECONDS: f64 = 600.0;
pub const MULTI_TOWER_REVIVE_SECONDS: f32 = 5.0;
pub const MULTI_TOWER_OFFSETS: [[f32; 3]; 3] =
    [[-400.0, 0.0, 0.0], [0.0, 0.0, 0.0], [400.0, 0.0, 0.0]];

#[derive(Clone, Debug, PartialEq)]
struct Tower {
    key: &'static str,
    position: [f32; 3],
    control: u8,
    progress: f32,
}

pub struct MultiTowerMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    last_tick: f64,
    towers: Vec<Tower>,
}

impl MultiTowerMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            last_tick: 0.0,
            towers: Vec::new(),
        })
    }

    pub fn tower_count(&self) -> usize {
        self.towers.len()
    }

    pub fn tower_progress(&self, key: &str) -> Option<f32> {
        self.towers
            .iter()
            .find(|tower| tower.key == key)
            .map(|tower| tower.progress)
    }

    pub fn team_progress(&self, team: u8) -> f32 {
        self.towers
            .iter()
            .filter(|tower| tower.control == team)
            .map(|tower| tower.progress)
            .sum()
    }

    fn target_total(&self) -> f32 {
        MULTI_TOWER_TARGET * self.towers.len() as f32
    }

    fn show_score(&self) -> ArenaFrame {
        score_frame(&[
            (BLUE_TEAM, self.team_progress(BLUE_TEAM).round() as u32),
            (RED_TEAM, self.team_progress(RED_TEAM).round() as u32),
        ])
    }

    fn tower_frames(&self, to: Option<u64>) -> Vec<ArenaFrame> {
        let keys: Vec<&str> = self.towers.iter().map(|tower| tower.key).collect();
        let positions: Vec<[f32; 3]> = self.towers.iter().map(|tower| tower.position).collect();
        let mut frames = Vec::new();
        if let Ok(body) = arena_messages::encode_create_occupy_area(&keys, &positions) {
            frames.push(ArenaFrame { to, body });
        }
        for tower in &self.towers {
            if let Ok(body) = arena_messages::encode_occupy_progress(
                tower.key,
                u64::from(tower.control),
                tower.progress,
                MULTI_TOWER_CAPTURE_RATE,
            ) {
                frames.push(ArenaFrame { to, body });
            }
            if let Ok(body) =
                arena_messages::encode_occupy_owner(tower.key, u64::from(tower.control))
            {
                frames.push(ArenaFrame { to, body });
            }
        }
        frames
    }

    fn settle_winner(&mut self, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        let target = self.target_total();
        if self.phase == ArenaPhase::Running
            && (self.team_progress(BLUE_TEAM) >= target || self.team_progress(RED_TEAM) >= target)
        {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
        tick
    }
}

impl machine::ModeStateMachine for MultiTowerMatch {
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

    fn start(&mut self, now: f64, anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        self.last_tick = now;
        self.towers = MULTI_TOWER_KEYS
            .into_iter()
            .zip(MULTI_TOWER_OFFSETS)
            .map(|(key, offset)| Tower {
                key,
                position: [
                    anchor[0] + offset[0],
                    anchor[1] + offset[1],
                    anchor[2] + offset[2],
                ],
                control: 0,
                progress: 0.0,
            })
            .collect();
        let (finish_time, mut tick) = machine::start_tick(now, MULTI_TOWER_BATTLE_SECONDS);
        self.finish_time = finish_time;
        tick.frames.extend(self.tower_frames(None));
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
        tick.frames.extend(self.tower_frames(Some(guid)));
        tick.frames.push(self.show_score());
        tick
    }

    fn tick(&mut self, now: f64, participants: &[ParticipantView]) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        tick = machine::revive_due_tick(&mut self.roster, now);
        let dt = (now - self.last_tick).max(0.0) as f32;
        self.last_tick = now;
        for tower in &mut self.towers {
            let mut blue = Vec::new();
            let mut red = Vec::new();
            for participant in participants {
                if !participant.entered
                    || !participant.alive
                    || !self.roster.is_alive(participant.guid)
                    || !inside_radius(participant.position, tower.position, MULTI_TOWER_RADIUS)
                {
                    continue;
                }
                match self.roster.team(participant.guid) {
                    Some(BLUE_TEAM) => blue.push(participant.guid),
                    Some(RED_TEAM) => red.push(participant.guid),
                    _ => {}
                }
            }
            blue.sort_unstable();
            red.sort_unstable();
            let contender = match (blue.is_empty(), red.is_empty()) {
                (false, true) => Some(BLUE_TEAM),
                (true, false) => Some(RED_TEAM),
                _ => None,
            };
            if let Some(team) = contender {
                if tower.control == 0 || tower.control == team {
                    tower.control = team;
                    tower.progress =
                        (tower.progress + MULTI_TOWER_CAPTURE_RATE * dt).min(MULTI_TOWER_TARGET);
                } else {
                    tower.progress = (tower.progress - MULTI_TOWER_CAPTURE_RATE * dt).max(0.0);
                    if tower.progress <= 0.0 {
                        tower.control = team;
                    }
                }
            }
            let in_range: Vec<u64> = blue.into_iter().chain(red).collect();
            if let Ok(body) = arena_messages::encode_occupy_guids(tower.key, &in_range) {
                tick.frames.push(ArenaFrame { to: None, body });
            }
            if let Ok(body) = arena_messages::encode_occupy_progress(
                tower.key,
                u64::from(tower.control),
                tower.progress,
                MULTI_TOWER_CAPTURE_RATE,
            ) {
                tick.frames.push(ArenaFrame { to: None, body });
            }
        }
        tick.frames.push(self.show_score());
        let mut winner = self.settle_winner(now);
        tick.frames.append(&mut winner.frames);
        tick.ended |= winner.ended;
        if self.phase == ArenaPhase::Running && now >= self.finish_time {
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
                .mark_dead(victim, now, MULTI_TOWER_REVIVE_SECONDS)
        {
            return tick;
        }
        self.roster.record_kill(killer, victim);
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            MULTI_TOWER_REVIVE_SECONDS,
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
        let mut frames = self.tower_frames(None);
        frames.push(self.show_score());
        frames
    }

    fn rank_json(&self) -> String {
        let scores: BTreeMap<u8, u32> = [
            (BLUE_TEAM, self.team_progress(BLUE_TEAM).round() as u32),
            (RED_TEAM, self.team_progress(RED_TEAM).round() as u32),
        ]
        .into_iter()
        .collect();
        machine::team_rank_json(&self.roster, &scores)
    }
}


