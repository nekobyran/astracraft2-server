//! Race family.
//!
//! `info_gameplay_race_const` supplies `LAST_TIME` 7200 s, six start points and
//! the finish-line sizes (`FINISHLINE_Z_SIZE` 10, `FINISHLINE_Y_SIZE` 60).
//! The static tables do not contain the scene-authored checkpoint list, so the
//! three-gate layout below is explicitly a private-server policy and is labelled
//! in the coverage report.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, inside_radius, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::ModeRule;
use std::collections::BTreeMap;

pub const RACE_LAST_TIME_SECONDS: f64 = 7200.0;
pub const RACE_FINISHLINE_Z_SIZE: f32 = 10.0;
pub const RACE_FINISHLINE_Y_SIZE: f32 = 60.0;
pub const RACE_CHECKPOINT_COUNT: usize = 3;
pub const RACE_CHECKPOINT_SPACING: f32 = 400.0;
pub const RACE_CHECKPOINT_RADIUS: f32 = 60.0;
pub const RACE_RESPAWN_SECONDS: f32 = 3.0;

pub struct RaceMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    anchor: [f32; 3],
    checkpoints: Vec<[f32; 3]>,
    progress: BTreeMap<u64, usize>,
    finishes: Vec<u64>,
}

impl RaceMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            anchor: [0.0; 3],
            checkpoints: Vec::new(),
            progress: BTreeMap::new(),
            finishes: Vec::new(),
        })
    }

    pub fn checkpoint(&self, index: usize) -> Option<[f32; 3]> {
        self.checkpoints.get(index).copied()
    }

    pub fn finish_line(&self) -> [f32; 3] {
        [
            self.anchor[0],
            self.anchor[1],
            self.anchor[2] + RACE_CHECKPOINT_SPACING * (RACE_CHECKPOINT_COUNT as f32 + 1.0),
        ]
    }

    /// Gate extents from `info_gameplay_race_const.FINISHLINE_Z_SIZE` (10) and
    /// `FINISHLINE_Y_SIZE` (60); the horizontal half-width reuses the checkpoint
    /// radius policy because the static table has no width field.
    fn inside_finish(&self, position: [f32; 3]) -> bool {
        let center = self.finish_line();
        (position[0] - center[0]).abs() <= RACE_CHECKPOINT_RADIUS
            && (position[1] - center[1]).abs() <= RACE_FINISHLINE_Y_SIZE * 0.5
            && (position[2] - center[2]).abs() <= RACE_FINISHLINE_Z_SIZE * 0.5
    }

    pub fn progress(&self, guid: u64) -> usize {
        self.progress.get(&guid).copied().unwrap_or(0)
    }

    pub fn finishes(&self) -> &[u64] {
        &self.finishes
    }

    fn show_rank(&self) -> ArenaFrame {
        let leader = self
            .progress
            .values()
            .copied()
            .max()
            .unwrap_or_default()
            .min(u32::MAX as usize) as u32;
        score_frame(&[(BLUE_TEAM, leader), (RED_TEAM, 0)])
    }

    fn record_finish(&mut self, guid: u64, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running
            || self.progress(guid) < self.checkpoints.len()
            || self.finishes.contains(&guid)
        {
            return tick;
        }
        self.finishes.push(guid);
        tick.frames.push(self.show_rank());
        let settled = self.settle(now);
        tick.frames.extend(settled.frames);
        tick.ended = true;
        tick
    }
}

impl machine::ModeStateMachine for RaceMatch {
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
        self.progress.entry(guid).or_default();
        self.roster.join_alternating(guid)
    }

    fn leave(&mut self, guid: u64) {
        self.roster.leave(guid);
        self.progress.remove(&guid);
        self.finishes.retain(|finished| *finished != guid);
    }

    fn start(&mut self, now: f64, anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        self.anchor = anchor;
        self.checkpoints = (0..RACE_CHECKPOINT_COUNT)
            .map(|index| {
                [
                    anchor[0],
                    anchor[1],
                    anchor[2] + RACE_CHECKPOINT_SPACING * (index as f32 + 1.0),
                ]
            })
            .collect();
        let (finish_time, mut tick) = machine::start_tick(now, RACE_LAST_TIME_SECONDS);
        self.finish_time = finish_time;
        tick.frames.push(self.show_rank());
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
        tick.frames.push(self.show_rank());
        tick
    }

    fn tick(&mut self, now: f64, participants: &[ParticipantView]) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        tick = machine::revive_due_tick(&mut self.roster, now);
        for participant in participants {
            if !participant.entered || !participant.alive || !self.roster.is_alive(participant.guid)
            {
                continue;
            }
            let next = self.progress(participant.guid);
            if let Some(checkpoint) = self.checkpoint(next)
                && inside_radius(participant.position, checkpoint, RACE_CHECKPOINT_RADIUS)
            {
                let mut passed = self.record_checkpoint(participant.guid, next, now);
                tick.frames.append(&mut passed.frames);
                tick.ended |= passed.ended;
            } else if next >= self.checkpoints.len() && self.inside_finish(participant.position) {
                let mut finished = self.record_finish(participant.guid, now);
                tick.frames.append(&mut finished.frames);
                tick.ended |= finished.ended;
                if self.phase == ArenaPhase::Ended {
                    return tick;
                }
            }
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
            || !self.roster.mark_dead(victim, now, RACE_RESPAWN_SECONDS)
        {
            return tick;
        }
        self.roster.record_kill(killer, victim);
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            RACE_RESPAWN_SECONDS,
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
        vec![self.show_rank()]
    }

    fn rank_json(&self) -> String {
        let mut rows: Vec<_> = self
            .roster
            .guids()
            .into_iter()
            .map(|guid| {
                let finish_rank = self
                    .finishes
                    .iter()
                    .position(|finished| *finished == guid)
                    .map(|rank| rank + 1);
                (guid, finish_rank, self.progress(guid))
            })
            .collect();
        rows.sort_by(|left, right| {
            left.1
                .unwrap_or(usize::MAX)
                .cmp(&right.1.unwrap_or(usize::MAX))
                .then(right.2.cmp(&left.2))
                .then(left.0.cmp(&right.0))
        });
        let rows: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, (guid, finish_rank, progress))| {
                serde_json::json!({
                    "team_id": self.roster.team(guid).unwrap_or(0),
                    "team_leader": guid,
                    "rank": index + 1,
                    "finish_rank": finish_rank,
                    "guids": [guid],
                    "checkpoint": progress,
                    "score": progress,
                    "progress": progress,
                    "extra_data": "{}",
                })
            })
            .collect();
        serde_json::Value::Array(rows).to_string()
    }
}

impl RaceMatch {
    pub fn record_checkpoint(&mut self, guid: u64, index: usize, _now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running || !self.roster.contains(guid) {
            return tick;
        }
        let progress = self.progress.entry(guid).or_default();
        if index != *progress || index >= self.checkpoints.len() {
            return tick;
        }
        *progress += 1;
        tick.frames.push(self.show_rank());
        tick
    }

    pub fn record_finish_event(&mut self, guid: u64, now: f64) -> ArenaTick {
        self.record_finish(guid, now)
    }
}


