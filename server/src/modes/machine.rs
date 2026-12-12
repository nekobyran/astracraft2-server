//! Shared participant bookkeeping and frame helpers for family state machines.
//!
//! Values in this module are either recovered constants from `info_match`,
//! `info_scene`, `info_*_party_config`, `info_gameplay_*` or explicitly named
//! private-server policy. No family invents an original score or timing value
//! without documenting it at the call site.

use super::ParticipantView;
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource, Revival};
use crate::arena_messages::{self, TeamVictoryInfo};
use crate::identity::modes::registry::{ModeRule, TeamRule};
use std::collections::BTreeMap;

pub const BLUE_TEAM: u8 = 1;
pub const RED_TEAM: u8 = 2;
pub const SOLO_TEAM: u8 = 0;

#[derive(Clone, Debug, PartialEq)]
pub struct Fighter {
    pub team: u8,
    pub kills: u32,
    pub deaths: u32,
    pub alive: bool,
    pub revive_at: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct Roster {
    fighters: BTreeMap<u64, Fighter>,
}

impl Roster {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn join_balanced(&mut self, guid: u64, rule: &ModeRule) -> u8 {
        if let Some(fighter) = self.fighters.get(&guid) {
            return fighter.team;
        }
        let team = match rule.team {
            TeamRule::Solo => SOLO_TEAM,
            TeamRule::Fixed { team_size, .. } => {
                let size = usize::from(team_size.max(1));
                let blue = self
                    .fighters
                    .values()
                    .filter(|fighter| fighter.team == BLUE_TEAM)
                    .count();
                let red = self
                    .fighters
                    .values()
                    .filter(|fighter| fighter.team == RED_TEAM)
                    .count();
                if blue < size && blue <= red {
                    BLUE_TEAM
                } else if red < size {
                    RED_TEAM
                } else if blue <= red {
                    BLUE_TEAM
                } else {
                    RED_TEAM
                }
            }
        };
        self.insert(guid, team);
        team
    }

    /// Football/race rows are two-sided even when `info_match` declares a solo
    /// team rule (for example 2000, a one-to-two player ball row).
    pub fn join_alternating(&mut self, guid: u64) -> u8 {
        if let Some(fighter) = self.fighters.get(&guid) {
            return fighter.team;
        }
        let blue = self
            .fighters
            .values()
            .filter(|fighter| fighter.team == BLUE_TEAM)
            .count();
        let red = self
            .fighters
            .values()
            .filter(|fighter| fighter.team == RED_TEAM)
            .count();
        let team = if blue <= red { BLUE_TEAM } else { RED_TEAM };
        self.insert(guid, team);
        team
    }

    fn insert(&mut self, guid: u64, team: u8) {
        self.fighters.insert(
            guid,
            Fighter {
                team,
                kills: 0,
                deaths: 0,
                alive: true,
                revive_at: None,
            },
        );
    }

    pub fn leave(&mut self, guid: u64) -> bool {
        self.fighters.remove(&guid).is_some()
    }

    pub fn contains(&self, guid: u64) -> bool {
        self.fighters.contains_key(&guid)
    }

    pub fn team(&self, guid: u64) -> Option<u8> {
        self.fighters.get(&guid).map(|fighter| fighter.team)
    }

    pub fn fighter(&self, guid: u64) -> Option<&Fighter> {
        self.fighters.get(&guid)
    }

    pub fn is_alive(&self, guid: u64) -> bool {
        self.fighters
            .get(&guid)
            .is_some_and(|fighter| fighter.alive)
    }

    pub fn mark_dead(&mut self, guid: u64, now: f64, respawn_seconds: f32) -> bool {
        let Some(fighter) = self.fighters.get_mut(&guid) else {
            return false;
        };
        if !fighter.alive {
            return false;
        }
        fighter.alive = false;
        fighter.deaths = fighter.deaths.saturating_add(1);
        fighter.revive_at = (respawn_seconds > 0.0).then_some(now + f64::from(respawn_seconds));
        true
    }

    pub fn record_kill(&mut self, killer: u64, victim: u64) {
        if killer == victim {
            return;
        }
        let victim_team = self.team(victim);
        if let Some(fighter) = self.fighters.get_mut(&killer)
            && victim_team != Some(fighter.team)
        {
            fighter.kills = fighter.kills.saturating_add(1);
        }
    }

    pub fn revive_due(&mut self, now: f64) -> Vec<u64> {
        let due: Vec<u64> = self
            .fighters
            .iter()
            .filter(|(_, fighter)| !fighter.alive && fighter.revive_at.is_some_and(|at| at <= now))
            .map(|(guid, _)| *guid)
            .collect();
        for guid in &due {
            if let Some(fighter) = self.fighters.get_mut(guid) {
                fighter.alive = true;
                fighter.revive_at = None;
            }
        }
        due
    }

    pub fn revive(&mut self, guid: u64) -> bool {
        let Some(fighter) = self.fighters.get_mut(&guid) else {
            return false;
        };
        if fighter.alive {
            return false;
        }
        fighter.alive = true;
        fighter.revive_at = None;
        true
    }

    pub fn guids(&self) -> Vec<u64> {
        self.fighters.keys().copied().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &Fighter)> {
        self.fighters.iter()
    }

    pub fn len(&self) -> usize {
        self.fighters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fighters.is_empty()
    }

    pub fn alive_count(&self) -> usize {
        self.fighters
            .values()
            .filter(|fighter| fighter.alive)
            .count()
    }

    pub fn alive_team_count(&self) -> usize {
        let mut teams = [false; 3];
        for fighter in self.fighters.values().filter(|fighter| fighter.alive) {
            if usize::from(fighter.team) < teams.len() {
                teams[usize::from(fighter.team)] = true;
            }
        }
        teams.into_iter().filter(|alive| *alive).count()
    }

    pub fn team_score(&self, team: u8) -> u32 {
        self.fighters
            .values()
            .filter(|fighter| fighter.team == team)
            .map(|fighter| fighter.kills)
            .sum()
    }
}

pub trait ModeStateMachine: Send {
    fn rule(&self) -> &'static ModeRule;
    fn phase(&self) -> ArenaPhase;
    fn roster(&self) -> &Roster;
    fn join(&mut self, guid: u64) -> u8;
    fn leave(&mut self, guid: u64);
    fn start(&mut self, now: f64, anchor: [f32; 3]) -> ArenaTick;
    fn rejoin(&mut self, guid: u64, anchor: [f32; 3]) -> ArenaTick;
    fn tick(&mut self, now: f64, participants: &[ParticipantView]) -> ArenaTick;
    fn football_ball(&self) -> Option<super::football::FootballBallSnapshot> {
        None
    }
    fn football_hold_ball(&mut self, _guid: u64, _owner: u64, _pos: [f32; 3]) -> bool {
        false
    }
    fn football_launch_ball(&mut self, _guid: u64, _owner: u64, _velocity: [f32; 3]) -> bool {
        false
    }
    fn football_release_ball(&mut self, _guid: u64, _owner: u64) -> bool {
        false
    }
    fn record_kill(
        &mut self,
        killer: u64,
        victim: u64,
        source: DamageSource,
        now: f64,
    ) -> ArenaTick {
        self.record_death(victim, killer, source, now)
    }
    fn record_death(
        &mut self,
        victim: u64,
        killer: u64,
        source: DamageSource,
        now: f64,
    ) -> ArenaTick;
    /// Builder-family placement event. Other families ignore it.
    fn record_block(&mut self, _guid: u64, _block_id: u64, _now: f64) -> ArenaTick {
        ArenaTick::default()
    }
    fn settle(&mut self, now: f64) -> ArenaTick;
    fn broadcast_frames(&self) -> Vec<ArenaFrame>;
    fn rank_json(&self) -> String {
        "[]".to_owned()
    }
    fn is_ended(&self) -> bool {
        self.phase() == ArenaPhase::Ended
    }
}

pub fn start_tick(now: f64, duration_seconds: f64) -> (f64, ArenaTick) {
    let finish_time = now + duration_seconds.max(0.0);
    let mut tick = ArenaTick::default();
    tick.frames.push(ArenaFrame {
        to: None,
        body: crate::arena_infinite::encode_gameplay_state(
            crate::arena_infinite::GAMEPLAY_START_STATE,
            finish_time,
            now,
        ),
    });
    (finish_time, tick)
}

pub fn score_frame(entries: &[(u8, u32)]) -> ArenaFrame {
    let rows = entries
        .iter()
        .map(|(team, score)| TeamVictoryInfo {
            team_id: u16::from(*team),
            progress: *score,
            tower_in_control: u16::from(*score > 0),
        })
        .collect::<Vec<_>>();
    ArenaFrame {
        to: None,
        body: arena_messages::encode_team_victory_info(&rows),
    }
}

pub fn stat_frames(roster: &Roster) -> Vec<ArenaFrame> {
    roster
        .iter()
        .map(|(guid, fighter)| ArenaFrame {
            to: Some(*guid),
            body: crate::arena_infinite::encode_combat_stat(fighter.kills, fighter.deaths),
        })
        .collect()
}

pub fn death_frames(
    roster: &Roster,
    victim: u64,
    source: DamageSource,
    respawn_seconds: f32,
) -> Vec<ArenaFrame> {
    let mut frames = Vec::new();
    for guid in roster.guids() {
        frames.push(ArenaFrame {
            to: Some(guid),
            body: if guid == victim {
                crate::arena_infinite::encode_tank_hero_die(source, respawn_seconds)
            } else {
                crate::arena_infinite::encode_tank_die(victim, source)
            },
        });
        if let Some(fighter) = roster.fighter(guid) {
            frames.push(ArenaFrame {
                to: Some(guid),
                body: crate::arena_infinite::encode_combat_stat(fighter.kills, fighter.deaths),
            });
        }
    }
    frames
}

pub fn revive_tick(guid: u64) -> ArenaTick {
    let mut tick = ArenaTick::default();
    tick.frames.push(ArenaFrame {
        to: None,
        body: crate::arena_infinite::encode_tank_revive(guid),
    });
    tick.revivals.push(Revival { guid, spawn: None });
    tick
}

/// Advances the roster's respawn deadline. Every family that can kill a
/// participant must call this from its own tick so humans and room robots use
/// the same revive transition.
pub fn revive_due_tick(roster: &mut Roster, now: f64) -> ArenaTick {
    let mut tick = ArenaTick::default();
    for guid in roster.revive_due(now) {
        let mut revived = revive_tick(guid);
        tick.frames.append(&mut revived.frames);
        tick.revivals.append(&mut revived.revivals);
    }
    tick
}

pub fn settle_tick(
    rule: &ModeRule,
    now: f64,
    start_time: f64,
    finish_time: f64,
    rank_json: &str,
    guids: &[u64],
) -> ArenaTick {
    let mut tick = ArenaTick::default();
    tick.ended = true;
    tick.frames.push(ArenaFrame {
        to: None,
        body: crate::arena_infinite::encode_gameplay_state(
            crate::arena_infinite::GAMEPLAY_END_STATE,
            finish_time,
            start_time,
        ),
    });
    for guid in guids {
        if let Ok(body) = crate::arena_infinite::encode_settle(
            rule.match_type,
            rank_json,
            "{}",
            "{}",
            0,
            0,
            0,
            0,
            0,
        ) {
            tick.frames.push(ArenaFrame {
                to: Some(*guid),
                body,
            });
        }
    }
    let _ = now;
    tick
}

pub fn team_rank_json(roster: &Roster, scores: &BTreeMap<u8, u32>) -> String {
    let mut rows = Vec::new();
    for (team, score) in scores {
        let guids: Vec<u64> = roster
            .iter()
            .filter(|(_, fighter)| fighter.team == *team)
            .map(|(guid, _)| *guid)
            .collect();
        if guids.is_empty() {
            continue;
        }
        let kills: u32 = roster
            .iter()
            .filter(|(_, fighter)| fighter.team == *team)
            .map(|(_, fighter)| fighter.kills)
            .sum();
        rows.push(serde_json::json!({
            "team_id": team,
            "team_leader": guids.first().copied().unwrap_or_default(),
            "rank": rows.len() + 1,
            "guids": guids,
            "kill_cnt": kills,
            "score": score,
            "progress": score,
            "extra_data": "{}",
        }));
    }
    serde_json::Value::Array(rows).to_string()
}

pub fn individual_rank_json(roster: &Roster, scores: &BTreeMap<u64, u32>) -> String {
    let mut entries: Vec<(u64, u32)> = scores.iter().map(|(guid, score)| (*guid, *score)).collect();
    entries.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    let rows = entries
        .into_iter()
        .enumerate()
        .map(|(index, (guid, score))| {
            let fighter = roster.fighter(guid);
            serde_json::json!({
                "team_id": fighter.map_or(0, |fighter| fighter.team),
                "team_leader": guid,
                "rank": index + 1,
                "guids": [guid],
                "kill_cnt": fighter.map_or(0, |fighter| fighter.kills),
                "score": score,
                "progress": score,
                "extra_data": "{}",
            })
        })
        .collect::<Vec<_>>();
    serde_json::Value::Array(rows).to_string()
}

pub fn distance_squared(left: [f32; 3], right: [f32; 3]) -> f32 {
    (left[0] - right[0]).powi(2) + (left[1] - right[1]).powi(2) + (left[2] - right[2]).powi(2)
}

pub fn inside_radius(position: [f32; 3], center: [f32; 3], radius: f32) -> bool {
    distance_squared(position, center) <= radius * radius
}
