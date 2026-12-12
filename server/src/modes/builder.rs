//! Builder family.
//!
//! `info_gameplay_builder_const.GAME_LAST_TIME` is 300 s and `REVIVE_CD` is 10 s.
//! `info_settle_block_cnt_builder` caps the recovered block-count scale at 300.
//! `info_match.win_condition` for the family is `最多方块数量`, so the winner is
//! the team with the highest placed-block count at settlement.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::ModeRule;
use std::collections::{BTreeMap, BTreeSet};

pub const BUILDER_GAME_SECONDS: f64 = 300.0;
pub const BUILDER_REVIVE_SECONDS: f32 = 10.0;
pub const BUILDER_TARGET_BLOCKS: u32 = 300;

pub struct BuilderMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    blocks: BTreeMap<u64, u32>,
    block_events: BTreeSet<u64>,
}

impl BuilderMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            blocks: BTreeMap::new(),
            block_events: BTreeSet::new(),
        })
    }

    pub fn blocks(&self, guid: u64) -> u32 {
        self.blocks.get(&guid).copied().unwrap_or(0)
    }

    pub fn team_blocks(&self, team: u8) -> u32 {
        self.roster
            .iter()
            .filter(|(_, fighter)| fighter.team == team)
            .map(|(guid, _)| self.blocks(*guid))
            .sum()
    }

    /// A placed-block event is keyed by the native block id so a retransmitted
    /// 1620 creation cannot inflate the score.
    pub fn record_block(&mut self, guid: u64, block_id: u64, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running
            || !self.roster.contains(guid)
            || !self.block_events.insert(block_id)
        {
            return tick;
        }
        let score = self.blocks.entry(guid).or_default();
        *score = score.saturating_add(1).min(BUILDER_TARGET_BLOCKS);
        tick.frames.push(self.show_score());
        if now >= self.finish_time {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
        tick
    }

    pub fn record_block_destroyed(&mut self, guid: u64, block_id: u64) {
        if self.phase != ArenaPhase::Running || !self.block_events.remove(&block_id) {
            return;
        }
        if let Some(score) = self.blocks.get_mut(&guid) {
            *score = score.saturating_sub(1);
        }
    }

    fn show_score(&self) -> ArenaFrame {
        score_frame(&[
            (BLUE_TEAM, self.team_blocks(BLUE_TEAM)),
            (RED_TEAM, self.team_blocks(RED_TEAM)),
        ])
    }
}

impl machine::ModeStateMachine for BuilderMatch {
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
        self.blocks.entry(guid).or_default();
        self.roster.join_balanced(guid, self.rule)
    }

    fn leave(&mut self, guid: u64) {
        self.roster.leave(guid);
        self.blocks.remove(&guid);
    }

    fn start(&mut self, now: f64, _anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        let (finish_time, mut tick) = machine::start_tick(now, BUILDER_GAME_SECONDS);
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
            || !self.roster.mark_dead(victim, now, BUILDER_REVIVE_SECONDS)
        {
            return tick;
        }
        self.roster.record_kill(killer, victim);
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            BUILDER_REVIVE_SECONDS,
        ));
        tick
    }

    fn record_block(&mut self, guid: u64, block_id: u64, now: f64) -> ArenaTick {
        BuilderMatch::record_block(self, guid, block_id, now)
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
        let mut rows = Vec::new();
        for team in [BLUE_TEAM, RED_TEAM] {
            let members: Vec<_> = self
                .roster
                .iter()
                .filter(|(_, fighter)| fighter.team == team)
                .collect();
            if members.is_empty() {
                continue;
            }
            let guids: Vec<u64> = members.iter().map(|(guid, _)| **guid).collect();
            let kills: u32 = members.iter().map(|(_, fighter)| fighter.kills).sum();
            let blocks = self.team_blocks(team);
            let player_blocks: Vec<_> = members
                .iter()
                .map(|(guid, _)| {
                    serde_json::json!({
                        "guid": guid,
                        "block_cnt": self.blocks(**guid),
                    })
                })
                .collect();
            rows.push(serde_json::json!({
                "team_id": team,
                "team_leader": guids.first().copied().unwrap_or_default(),
                "rank": rows.len() + 1,
                "guids": guids,
                "kill_cnt": kills,
                "block_cnt": blocks,
                "score": blocks,
                "progress": blocks,
                "player_blocks": player_blocks,
                "extra_data": serde_json::json!({
                    "block_cnt": blocks,
                    "players": player_blocks,
                })
                .to_string(),
            }));
        }
        serde_json::Value::Array(rows).to_string()
    }
}


