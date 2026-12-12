//! 无限擂台 (infinite arena) rules for original match types 700/701/702/703/704.
//!
//! Everything here is scoped to that family. The wire layout of every message
//! written by this module is taken from the recovered IDL
//! (`share_protocol/{game2client,client2game,table}.nxs`); the client functions
//! that consume each field are listed in
//! `ReferenceData/infinite-arena-rules-20261031/protocol-contract.json`.
//!
//! The room state is self-contained: it owns the battle clock, kill/death
//! counters, top player, respawn cooldown and the settle payload. Callers feed
//! it server time in unix seconds (the same base the client derives from
//! `s_ntp_request` 1020) and forward the returned frames, because 1598/1407 carry
//! an ABSOLUTE deadline and `time_sync.get_server_time()` subtracts it from the
//! client clock.

use crate::fields::{self, FieldError};
use crate::wire;
use std::collections::BTreeMap;

pub const MATCH_TYPE_INFINITE_ARENA_STANDARD: u16 = 700;
pub const MATCH_TYPE_INFINITE_ARENA_FIERCE: u16 = 701;
pub const MATCH_TYPE_ARENA_STANDARD_CUSTOM: u16 = 702;
pub const MATCH_TYPE_ARENA_FIERCE_CUSTOM: u16 = 703;
pub const MATCH_TYPE_ARENA_THREE_PLAYER: u16 = 704;

/// `share_const.DMG_SRC_*` recovered from share_const.nxs.
pub const DMG_SRC_SHOT: u16 = 0;
pub const DMG_SRC_FALL: u16 = 8;
pub const DMG_SRC_UNKNOWN: u16 = 255;

/// `share_const.TANK_UP_SOURCE_REVIVE`. Game1000 uses this source when the
/// respawned tank is pushed back to the client.
pub const TANK_UP_SOURCE_REVIVE: u16 = 2;

/// `share_const.GAMEPLAY_*_STATE` values used by 1407.
pub const GAMEPLAY_START_STATE: u32 = 2;
pub const GAMEPLAY_END_STATE: u32 = 3;

/// `info_revive_config_const.AUTO_REVIVE_TIME`. The original server value is
/// not observable; this recovered constant is the only revivable delay in the
/// archive.
pub const AUTO_REVIVE_SECONDS: f32 = 20.0;

/// One recovered `info_match` row of the family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InfiniteArenaMatch {
    pub match_type: u16,
    pub name: &'static str,
    pub game_type: &'static str,
    pub party_key: &'static str,
    pub scene: u16,
    pub min_players: usize,
    pub max_players: usize,
}

const MATCHES: [InfiniteArenaMatch; 5] = [
    InfiniteArenaMatch {
        match_type: MATCH_TYPE_INFINITE_ARENA_STANDARD,
        name: "标准擂台",
        game_type: "infinite_arena_standard",
        party_key: "COMBAT.INFINITE_ARENA",
        scene: 224,
        min_players: 6,
        max_players: 6,
    },
    InfiniteArenaMatch {
        match_type: MATCH_TYPE_INFINITE_ARENA_FIERCE,
        name: "激斗擂台",
        game_type: "infinite_arena_fierce",
        party_key: "COMBAT.INFINITE_ARENA_FIERCE",
        scene: 226,
        min_players: 6,
        max_players: 6,
    },
    InfiniteArenaMatch {
        match_type: MATCH_TYPE_ARENA_STANDARD_CUSTOM,
        name: "标准擂台",
        game_type: "infinite_arena_standard",
        party_key: "COMBAT.INFINITE_ARENA",
        scene: 240,
        min_players: 1,
        max_players: 6,
    },
    InfiniteArenaMatch {
        match_type: MATCH_TYPE_ARENA_FIERCE_CUSTOM,
        name: "激斗擂台",
        game_type: "infinite_arena_fierce",
        party_key: "COMBAT.INFINITE_ARENA_FIERCE",
        scene: 241,
        min_players: 1,
        max_players: 6,
    },
    InfiniteArenaMatch {
        match_type: MATCH_TYPE_ARENA_THREE_PLAYER,
        name: "标准擂台",
        game_type: "infinite_arena_standard",
        party_key: "COMBAT.INFINITE_ARENA",
        scene: 224,
        min_players: 3,
        max_players: 3,
    },
];

pub fn is_infinite_arena(match_type: u16) -> bool {
    MATCHES.iter().any(|row| row.match_type == match_type)
}

pub fn match_row(match_type: u16) -> Option<&'static InfiniteArenaMatch> {
    MATCHES.iter().find(|row| row.match_type == match_type)
}

/// Room size from the recovered `info_match` row.
pub fn capacity(match_type: u16) -> Option<usize> {
    match_row(match_type).map(|row| row.max_players)
}

/// `info_scene` group whose low byte the scene id must carry.
pub fn scene_group(match_type: u16) -> Option<u16> {
    match_row(match_type).map(|row| row.scene)
}

/// `info_match.party_key`: every arena room uses the `COMBAT.INFINITE_ARENA*`
/// templates, which do not define `win_type`, so the client ranks by
/// `team_kill_counts`.
pub fn party_key(match_type: u16) -> Option<&'static str> {
    match_row(match_type).map(|row| row.party_key)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DamageSource {
    pub player_id: u64,
    pub weapon_type: u32,
    pub source_type: u16,
}

impl DamageSource {
    pub fn shot_by(player_id: u64, weapon_type: u32) -> Self {
        Self {
            player_id,
            weapon_type,
            source_type: DMG_SRC_SHOT,
        }
    }

    pub fn environment(player_id: u64, source_type: u16) -> Self {
        Self {
            player_id,
            weapon_type: 0,
            source_type,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.player_id == 0 && self.weapon_type == 0 && self.source_type == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArenaPhase {
    Prepare,
    Running,
    Ended,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArenaPolicy {
    /// Battle length. The recovered settle table stops at 1800s, so 1800 is the
    /// longest battle the client can score; the original live value is unknown.
    pub battle_seconds: f64,
    pub revive_cooldown_seconds: f32,
    /// Respawn poses in world space. The caller supplies them from scene data;
    /// `info_revive_pos_rot` is not decoded yet, so no default list is invented.
    pub spawn_points: Vec<[f32; 3]>,
    /// Period of 1601 `c_infinite_arena_sync_combat_time`.
    pub combat_time_sync_seconds: f64,
}

impl ArenaPolicy {
    pub fn new(spawn_points: Vec<[f32; 3]>) -> Self {
        Self {
            battle_seconds: 1800.0,
            revive_cooldown_seconds: AUTO_REVIVE_SECONDS,
            spawn_points,
            combat_time_sync_seconds: 1.0,
        }
    }
}

impl Default for ArenaPolicy {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Competitor {
    /// Scene tank guid; every encoded message uses this id.
    pub guid: u64,
    /// Persistent account id, used by the settle `extra_data` key.
    pub player_id: u64,
    pub name: String,
    pub kills: u32,
    pub deaths: u32,
    /// Server-side hit telemetry from the AI path. The recovered catalog has
    /// `max_hp` but no per-shot damage value, so a hit is never a kill.
    pub hits: u32,
    /// Consecutive kills, reset on death.
    pub streak: u32,
    pub max_streak: u32,
    pub alive: bool,
    /// Server time (unix seconds) when the auto revive is due.
    pub revive_at: Option<f64>,
    pub spawn_index: usize,
    pub settled: bool,
}

/// One `infinite_arena_rank_entry` of 1597.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankEntry {
    pub team_id: u64,
    pub team_leader: u64,
    pub rank: u32,
    pub guids: Vec<u64>,
    pub names: Vec<Vec<u8>>,
    pub kill_counts: Vec<u32>,
    pub team_kill_counts: u32,
    pub cur_kill_counts: Vec<u32>,
    pub team_cur_kill_counts: u32,
    pub team_num_of_life: u32,
}

/// A frame with an optional single recipient. `None` broadcasts to every
/// connected member of the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArenaFrame {
    pub to: Option<u64>,
    pub body: Vec<u8>,
}

/// A respawn the caller still has to place: send the tank pose (110/1000) for
/// `spawn` after the returned frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Revival {
    pub guid: u64,
    pub spawn: Option<[f32; 3]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArenaTick {
    pub frames: Vec<ArenaFrame>,
    pub revivals: Vec<Revival>,
    pub ended: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArenaError {
    NotInfiniteArena,
    UnknownMember,
    NotRunning,
    SelfKill,
    TargetNotAlive,
    Cooldown,
    AlreadyRunning,
}

/// Recovered kill-reward row rule of `info_settle_infinite_arena_settle_kills`:
/// Every row has points = 18 * kills, gold = points / 3 and grade capped at
/// 100 after increasing by 10 per kill.
fn kill_reward(kills: u32) -> (f64, f64) {
    let points = 18.0 * f64::from(kills.min(500));
    (points / 3.0, f64::from(kills.min(10)) * 10.0)
}

/// `info_settle_infinite_arena_time_battle`: 151 rows, points = 450 - 3 * ((1800
/// - seconds) / 12) clamped at zero, gold and grade both 0.
pub fn battle_time_points(seconds: f64) -> f64 {
    if seconds >= 1800.0 {
        return 450.0;
    }
    if seconds <= 0.0 {
        return 0.0;
    }
    let steps = ((1800.0 - seconds) / 12.0).floor();
    (450.0 - 3.0 * steps).max(0.0)
}

/// Client-side settle numbers of one competitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArenaReward {
    pub settle_kill_reward: f64,
    pub battle_time_reward: f64,
    /// Recovered `info_settle_infinite_arena_time_battle.season_points` column.
    pub time_points: f64,
    pub kill_grade: f64,
    pub current_streak_grade: f64,
    pub battle_time_grade: f64,
    pub total_grade: f64,
}

impl ArenaReward {
    pub fn compute(kills: u32, current_streak: u32, battle_seconds: f64) -> Self {
        let (kills_gold, kill_grade) = kill_reward(kills);
        // The total-grade composition is not recovered. Preserve the existing
        // total independently from the now table-backed detail grades.
        let battle_time_grade = 0.0;
        Self {
            settle_kill_reward: kills_gold,
            // `info_settle_infinite_arena_time_battle.season_gold` is 0 in every
            // recovered row.
            battle_time_reward: 0.0,
            time_points: battle_time_points(battle_seconds),
            kill_grade,
            // Match the pre_max_kill_num value currently emitted in rank JSON;
            // the original server's source for that value is not recovered.
            current_streak_grade: f64::from(current_streak.min(5)) * 20.0,
            battle_time_grade,
            total_grade: if kills == 0 { 0.0 } else { 100.0 },
        }
    }

    /// `gameplay_infinite_arena.WEEKEND_REWARD_RATE`.
    pub fn season_gold(&self, weekend: bool) -> f64 {
        let total = self.settle_kill_reward + self.battle_time_reward;
        if weekend {
            (total * 1.3).floor()
        } else {
            total
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArenaSnapshot {
    pub match_type: u16,
    pub phase: ArenaPhase,
    pub start_time: f64,
    pub finish_time: f64,
    pub top_player: Option<u64>,
    pub competitors: Vec<Competitor>,
}

pub struct InfiniteArena {
    match_type: u16,
    policy: ArenaPolicy,
    phase: ArenaPhase,
    start_time: f64,
    finish_time: f64,
    ended_at: f64,
    competitors: BTreeMap<u64, Competitor>,
    top_player: Option<u64>,
    spawn_cursor: usize,
    next_combat_time_sync: f64,
}

impl InfiniteArena {
    pub fn new(match_type: u16, policy: ArenaPolicy) -> Result<Self, ArenaError> {
        if !is_infinite_arena(match_type) {
            return Err(ArenaError::NotInfiniteArena);
        }
        Ok(Self {
            match_type,
            policy,
            phase: ArenaPhase::Prepare,
            start_time: 0.0,
            finish_time: 0.0,
            ended_at: 0.0,
            competitors: BTreeMap::new(),
            top_player: None,
            spawn_cursor: 0,
            next_combat_time_sync: 0.0,
        })
    }

    pub fn match_type(&self) -> u16 {
        self.match_type
    }

    pub fn phase(&self) -> ArenaPhase {
        self.phase
    }

    pub fn policy(&self) -> &ArenaPolicy {
        &self.policy
    }

    pub fn finish_time(&self) -> f64 {
        self.finish_time
    }

    pub fn start_time(&self) -> f64 {
        self.start_time
    }

    pub fn remaining_seconds(&self, now: f64) -> f64 {
        (self.finish_time - now).max(0.0)
    }

    pub fn battle_seconds(&self, now: f64) -> f64 {
        if self.phase == ArenaPhase::Prepare {
            return 0.0;
        }
        let end = if self.phase == ArenaPhase::Ended {
            self.ended_at
        } else {
            now
        };
        (end - self.start_time).clamp(0.0, self.policy.battle_seconds)
    }

    pub fn competitor(&self, guid: u64) -> Option<&Competitor> {
        self.competitors.get(&guid)
    }

    pub fn competitors(&self) -> impl Iterator<Item = &Competitor> {
        self.competitors.values()
    }

    pub fn len(&self) -> usize {
        self.competitors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.competitors.is_empty()
    }

    pub fn top_player(&self) -> Option<u64> {
        self.top_player
    }

    pub fn snapshot(&self) -> ArenaSnapshot {
        ArenaSnapshot {
            match_type: self.match_type,
            phase: self.phase,
            start_time: self.start_time,
            finish_time: self.finish_time,
            top_player: self.top_player,
            competitors: self.competitors.values().cloned().collect(),
        }
    }

    /// Adds a member. Re-joining keeps the recovered counters of the first
    /// insertion, the same way the client keeps `combat_tank.kill_cnt`.
    pub fn add_member(&mut self, guid: u64, player_id: u64, name: impl Into<String>) -> bool {
        if let Some(member) = self.competitors.get_mut(&guid) {
            member.player_id = player_id;
            member.name = name.into();
            return false;
        }
        self.competitors.insert(
            guid,
            Competitor {
                guid,
                player_id,
                name: name.into(),
                kills: 0,
                deaths: 0,
                hits: 0,
                streak: 0,
                max_streak: 0,
                alive: true,
                revive_at: None,
                spawn_index: 0,
                settled: false,
            },
        );
        true
    }

    pub fn remove_member(&mut self, guid: u64) -> bool {
        let removed = self.competitors.remove(&guid).is_some();
        if self.top_player == Some(guid) {
            self.top_player = None;
            self.recompute_top();
        }
        removed
    }

    pub fn set_spawn_points(&mut self, spawn_points: Vec<[f32; 3]>) {
        self.policy.spawn_points = spawn_points;
    }

    pub fn set_revive_cooldown(&mut self, seconds: f32) {
        self.policy.revive_cooldown_seconds = seconds.max(0.0);
    }

    /// Starts the battle: 1598 `c_infinite_arena_start` plus the 1407
    /// `c_gameplay_state` transition to GAMEPLAY_START_STATE.
    pub fn start(&mut self, now: f64) -> Result<ArenaTick, ArenaError> {
        if self.phase != ArenaPhase::Prepare {
            return Err(ArenaError::AlreadyRunning);
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        self.finish_time = now + self.policy.battle_seconds;
        self.ended_at = 0.0;
        self.next_combat_time_sync = now + self.policy.combat_time_sync_seconds;
        for member in self.competitors.values_mut() {
            member.alive = true;
            member.revive_at = None;
            member.settled = false;
        }
        let mut tick = ArenaTick::default();
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_start(self.finish_time),
        });
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_gameplay_state(GAMEPLAY_START_STATE, self.finish_time, self.start_time),
        });
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_combat_time(0.0),
        });
        tick.frames.extend(self.stats_frames());
        tick.frames.extend(self.rank_frames());
        tick.frames.push(ArenaFrame {
            to: None,
            body: self
                .top_pos_frame()
                .unwrap_or_else(|| encode_top_pos(0, &[], &[])),
        });
        Ok(tick)
    }

    /// Records one resolved hit from the AI/weapon path. This is telemetry for
    /// the server only; it never changes kills or deaths.
    pub fn record_hit(&mut self, shooter: u64, victim: u64) -> Result<(), ArenaError> {
        if !self.competitors.contains_key(&shooter) || !self.competitors.contains_key(&victim) {
            return Err(ArenaError::UnknownMember);
        }
        let member = self.competitors.get_mut(&shooter).expect("checked above");
        member.hits = member.hits.saturating_add(1);
        Ok(())
    }

    /// Frames a member needs after re-entering a room that already started:
    /// the current deadline/state, the shared standings and its own counters.
    pub fn rejoin_frames(&self, guid: u64, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if !self.competitors.contains_key(&guid) {
            return tick;
        }
        if self.phase == ArenaPhase::Running {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: encode_start(self.finish_time),
            });
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: encode_gameplay_state(
                    GAMEPLAY_START_STATE,
                    self.finish_time,
                    self.start_time,
                ),
            });
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: encode_combat_time(self.battle_seconds(now)),
            });
        }
        tick.frames.extend(self.stats_frames());
        tick.frames.extend(self.rank_frames());
        if let Some(body) = self.top_pos_frame() {
            tick.frames.push(ArenaFrame { to: None, body });
        }
        tick
    }

    /// Applies a death whose `damage_source` is already known. A source that
    /// points at another live member is credited as a kill; anything else
    /// (zero guid, self, unknown guid) is a plain death.
    pub fn apply_death_source(
        &mut self,
        victim: u64,
        source: DamageSource,
        now: f64,
    ) -> Result<ArenaTick, ArenaError> {
        if !self.competitors.contains_key(&victim) {
            return Err(ArenaError::UnknownMember);
        }
        if source.player_id != 0
            && source.player_id != victim
            && self.competitors.contains_key(&source.player_id)
        {
            return self.record_kill(source.player_id, victim, source, now);
        }
        self.record_death(victim, source, now)
    }

    /// Per-recipient counters (328 own kills/deaths and 1600 own kill count).
    pub fn stats_frames(&self) -> Vec<ArenaFrame> {
        self.competitors
            .values()
            .flat_map(|member| {
                [
                    ArenaFrame {
                        to: Some(member.guid),
                        body: encode_combat_stat(member.kills, member.deaths),
                    },
                    ArenaFrame {
                        to: Some(member.guid),
                        body: encode_kill_cnt(member.kills as i32),
                    },
                ]
            })
            .collect()
    }

    /// Applies one kill: the victim dies, the killer gains a kill and a streak
    /// point. The killer must be a different member.
    pub fn record_kill(
        &mut self,
        killer: u64,
        victim: u64,
        source: DamageSource,
        now: f64,
    ) -> Result<ArenaTick, ArenaError> {
        if killer == victim {
            return Err(ArenaError::SelfKill);
        }
        self.require_running()?;
        if !self.competitors.contains_key(&killer) || !self.competitors.contains_key(&victim) {
            return Err(ArenaError::UnknownMember);
        }
        if !self.competitors[&victim].alive {
            return Err(ArenaError::TargetNotAlive);
        }
        {
            let killer_state = self.competitors.get_mut(&killer).expect("checked above");
            killer_state.kills = killer_state.kills.saturating_add(1);
            killer_state.streak = killer_state.streak.saturating_add(1);
            killer_state.max_streak = killer_state.max_streak.max(killer_state.streak);
        }
        self.kill_victim(victim, now);
        Ok(self.death_tick(killer, victim, source))
    }

    /// A death without a killer (fall, self destruct, system kill).
    pub fn record_death(
        &mut self,
        victim: u64,
        source: DamageSource,
        now: f64,
    ) -> Result<ArenaTick, ArenaError> {
        self.require_running()?;
        if !self.competitors.contains_key(&victim) {
            return Err(ArenaError::UnknownMember);
        }
        if !self.competitors[&victim].alive {
            return Err(ArenaError::TargetNotAlive);
        }
        self.kill_victim(victim, now);
        Ok(self.death_tick(victim, victim, source))
    }

    /// Handles `s_tank_revive`. The arena death path hides the revive panel, so
    /// the normal respawn is the automatic one in `tick`; a client request is
    /// still honoured once the cooldown is over.
    pub fn revive(&mut self, guid: u64, now: f64) -> Result<ArenaTick, ArenaError> {
        self.require_running()?;
        let member = self
            .competitors
            .get(&guid)
            .ok_or(ArenaError::UnknownMember)?;
        if member.alive {
            return Ok(ArenaTick::default());
        }
        if member.revive_at.is_some_and(|at| at > now) {
            return Err(ArenaError::Cooldown);
        }
        Ok(self.revive_now(guid))
    }

    /// Advances the room: auto revives, the periodic 1601 combat-time sync and
    /// the settle broadcast when the countdown reaches zero.
    pub fn tick(&mut self, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        let due: Vec<u64> = if now >= self.finish_time {
            Vec::new()
        } else {
            self.competitors
                .values()
                .filter(|member| !member.alive && member.revive_at.is_some_and(|at| at <= now))
                .map(|member| member.guid)
                .collect()
        };
        for guid in due {
            let mut revived = self.revive_now(guid);
            tick.frames.append(&mut revived.frames);
            tick.revivals.append(&mut revived.revivals);
        }
        if now < self.finish_time && now >= self.next_combat_time_sync {
            self.next_combat_time_sync = now + self.policy.combat_time_sync_seconds.max(0.1);
            tick.frames.push(ArenaFrame {
                to: None,
                body: encode_combat_time(self.battle_seconds(now)),
            });
        }
        if now >= self.finish_time {
            let mut ended = self.finish();
            tick.frames.append(&mut ended.frames);
            tick.ended = true;
        }
        tick
    }

    /// `s_request_infinite_settle`: settles one member and leaves the others in
    /// the battle. When every member has settled the room ends.
    pub fn settle_for(&mut self, guid: u64, now: f64) -> Result<Vec<ArenaFrame>, ArenaError> {
        if self.phase == ArenaPhase::Prepare {
            return Err(ArenaError::NotRunning);
        }
        let member = self
            .competitors
            .get_mut(&guid)
            .ok_or(ArenaError::UnknownMember)?;
        member.settled = true;
        let frames = self.settle_frames_for(guid, self.battle_seconds(now));
        if self.phase == ArenaPhase::Running
            && self.competitors.values().all(|member| member.settled)
        {
            self.ended_at = now.min(self.finish_time);
            self.phase = ArenaPhase::Ended;
        }
        Ok(frames)
    }

    /// Ends the battle and produces one `c_io_sync_ret` per member.
    pub fn finish(&mut self) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase == ArenaPhase::Ended {
            return tick;
        }
        self.ended_at = self.finish_time;
        self.phase = ArenaPhase::Ended;
        tick.ended = true;
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_combat_time(self.battle_seconds(self.finish_time)),
        });
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_gameplay_state(GAMEPLAY_END_STATE, self.finish_time, self.start_time),
        });
        let guids: Vec<u64> = self.competitors.keys().copied().collect();
        for guid in guids {
            tick.frames
                .extend(self.settle_frames_for(guid, self.policy.battle_seconds));
        }
        tick
    }

    /// Current standings, highest `team_kill_counts` first (the key the client
    /// uses for this family), deaths ascending, guid ascending.
    pub fn ranks(&self) -> Vec<RankEntry> {
        let mut ordered: Vec<&Competitor> = self.competitors.values().collect();
        ordered.sort_by(|a, b| {
            b.kills
                .cmp(&a.kills)
                .then(a.deaths.cmp(&b.deaths))
                .then(a.guid.cmp(&b.guid))
        });
        ordered
            .into_iter()
            .enumerate()
            .map(|(index, member)| RankEntry {
                team_id: member.guid,
                team_leader: member.guid,
                rank: index as u32 + 1,
                guids: vec![member.guid],
                names: vec![member.name.clone().into_bytes()],
                kill_counts: vec![member.kills],
                team_kill_counts: member.kills,
                cur_kill_counts: vec![member.streak],
                team_cur_kill_counts: member.streak,
                // The 700 family has no revive win type; this scalar is written
                // because it is required by the IDL and never read here.
                team_num_of_life: 0,
            })
            .collect()
    }

    pub fn reward(&self, guid: u64, now: f64) -> Option<ArenaReward> {
        self.competitors.get(&guid).map(|member| {
            ArenaReward::compute(member.kills, member.streak, self.battle_seconds(now))
        })
    }

    fn require_running(&self) -> Result<(), ArenaError> {
        (self.phase == ArenaPhase::Running)
            .then_some(())
            .ok_or(ArenaError::NotRunning)
    }

    fn kill_victim(&mut self, victim: u64, now: f64) {
        let member = self
            .competitors
            .get_mut(&victim)
            .expect("checked by caller");
        member.deaths = member.deaths.saturating_add(1);
        member.streak = 0;
        member.alive = false;
        member.revive_at = Some(now + f64::from(self.policy.revive_cooldown_seconds.max(0.0)));
    }

    fn death_tick(&mut self, killer: u64, victim: u64, source: DamageSource) -> ArenaTick {
        let mut tick = ArenaTick::default();
        let left_time = self.policy.revive_cooldown_seconds;
        for guid in self.competitors.keys().copied().collect::<Vec<_>>() {
            if guid == victim {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body: encode_tank_hero_die(source, left_time),
                });
            } else {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body: encode_tank_die(victim, source),
                });
            }
            if let Some(body) = self.combat_stat_frame(guid) {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body,
                });
            }
        }
        if killer != victim
            && let Some(member) = self.competitors.get(&killer)
        {
            tick.frames.push(ArenaFrame {
                to: Some(killer),
                body: encode_cur_max_kill_cnt(killer, member.max_streak),
            });
            tick.frames.push(ArenaFrame {
                to: Some(killer),
                body: encode_kill_cnt(member.kills as i32),
            });
        }
        self.recompute_top();
        tick.frames.extend(self.rank_frames());
        if let Some(body) = self.top_pos_frame() {
            tick.frames.push(ArenaFrame { to: None, body });
        }
        tick
    }

    fn revive_now(&mut self, guid: u64) -> ArenaTick {
        let spawn = self.take_spawn(guid);
        let mut tick = ArenaTick::default();
        if let Some(member) = self.competitors.get_mut(&guid) {
            member.alive = true;
            member.revive_at = None;
        }
        tick.frames.push(ArenaFrame {
            to: None,
            body: encode_tank_revive(guid),
        });
        if let Some(body) = self.combat_stat_frame(guid) {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body,
            });
        }
        tick.revivals.push(Revival { guid, spawn });
        tick
    }

    fn take_spawn(&mut self, guid: u64) -> Option<[f32; 3]> {
        if self.policy.spawn_points.is_empty() {
            return None;
        }
        let index = self.spawn_cursor % self.policy.spawn_points.len();
        self.spawn_cursor = self.spawn_cursor.wrapping_add(1);
        if let Some(member) = self.competitors.get_mut(&guid) {
            member.spawn_index = index;
        }
        self.policy.spawn_points.get(index).copied()
    }

    fn combat_stat_frame(&self, guid: u64) -> Option<Vec<u8>> {
        self.competitors
            .get(&guid)
            .map(|member| encode_combat_stat(member.kills, member.deaths))
    }

    /// 1597 is per recipient: `settle_kill_num` feeds the local hero's settle
    /// reward, while `rank_data` is the shared ranking.
    fn rank_frames(&self) -> Vec<ArenaFrame> {
        let ranks = self.ranks();
        self.competitors
            .values()
            .filter_map(|member| {
                encode_rank_sync(&ranks, member.kills)
                    .ok()
                    .map(|body| ArenaFrame {
                        to: Some(member.guid),
                        body,
                    })
            })
            .collect()
    }

    fn top_pos_frame(&self) -> Option<Vec<u8>> {
        let top = self.top_player?;
        let member = self.competitors.get(&top)?;
        let pose = (!self.policy.spawn_points.is_empty())
            .then(|| {
                self.policy
                    .spawn_points
                    .get(member.spawn_index % self.policy.spawn_points.len())
                    .copied()
            })
            .flatten();
        Some(match pose {
            Some(pose) => encode_top_pos(self.start_time as u64, &[top], &[pose]),
            None => encode_top_pos(self.start_time as u64, &[top], &[[0.0; 3]]),
        })
    }

    fn recompute_top(&mut self) {
        let incumbent = self.top_player;
        let best = self
            .competitors
            .values()
            .max_by(|a, b| {
                a.kills
                    .cmp(&b.kills)
                    // Keep the incumbent leader on a tie.
                    .then_with(|| (Some(a.guid) == incumbent).cmp(&(Some(b.guid) == incumbent)))
                    .then(b.guid.cmp(&a.guid))
            })
            .map(|member| member.guid);
        self.top_player = best.filter(|guid| {
            self.competitors
                .get(guid)
                .is_some_and(|member| member.kills > 0)
        });
    }

    fn settle_frames_for(&self, guid: u64, battle_seconds: f64) -> Vec<ArenaFrame> {
        let Some(member) = self.competitors.get(&guid) else {
            return Vec::new();
        };
        let ranks = self.ranks();
        let rank_data = settle_rank_json(&ranks);
        let reward = ArenaReward::compute(member.kills, member.streak, battle_seconds);
        let reward_json = settle_reward_json(&reward);
        match encode_settle(
            self.match_type,
            &rank_data,
            &reward_json,
            "{}",
            0,
            0,
            0,
            0,
            0,
        ) {
            Ok(body) => vec![ArenaFrame {
                to: Some(guid),
                body,
            }],
            Err(_) => Vec::new(),
        }
    }
}

/// `c_io_sync_ret` rank payload. `_evt_gameplay_settle` json.loads the list and
/// then decodes each entry's nested `extra_data` string.
pub fn settle_rank_json(ranks: &[RankEntry]) -> String {
    let entries: Vec<serde_json::Value> = ranks
        .iter()
        .map(|entry| {
            let guid = entry.guids.first().copied().unwrap_or_default();
            let name = entry
                .names
                .first()
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .unwrap_or_default();
            let kills = entry.kill_counts.first().copied().unwrap_or_default();
            let streak = entry.cur_kill_counts.first().copied().unwrap_or_default();
            let extra = serde_json::json!({
                guid.to_string(): {
                    "kill_cnt": kills,
                    "pre_max_kill_num": streak,
                }
            })
            .to_string();
            serde_json::json!({
                "team_id": entry.team_id,
                "team_leader": entry.team_leader,
                "rank": entry.rank,
                "guids": entry.guids,
                "names": [name],
                "kill_cnt": kills,
                "pre_max_kill_num": streak,
                "extra_data": extra,
            })
        })
        .collect();
    serde_json::Value::Array(entries).to_string()
}

/// `settle_reward_show_config` only reads `<key>_grade` and `total_grade` for
/// this family.
pub fn settle_reward_json(reward: &ArenaReward) -> String {
    serde_json::json!({
        "kill_cnt_grade": reward.kill_grade,
        "pre_max_kill_num_grade": reward.current_streak_grade,
        "time_battle_grade": reward.battle_time_grade,
        "total_grade": reward.total_grade,
    })
    .to_string()
}

fn message_id(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message ID")
}

/// Game1598 `c_infinite_arena_start { finish_time:double }` (absolute seconds).
pub fn encode_start(finish_time: f64) -> Vec<u8> {
    let mut out = message_id(1598);
    out.extend(fields::encode_f64(finish_time));
    out
}

/// Game1601 `c_infinite_arena_sync_combat_time { combat_time:double }`.
pub fn encode_combat_time(combat_time: f64) -> Vec<u8> {
    let mut out = message_id(1601);
    out.extend(fields::encode_f64(combat_time));
    out
}

/// Game1600 `c_infinite_arena_kill_cnt { kill_cnt:int32 }`.
pub fn encode_kill_cnt(kill_cnt: i32) -> Vec<u8> {
    let mut out = message_id(1600);
    out.extend(fields::encode_i32(kill_cnt));
    out
}

/// Game1597 `c_infinite_arena_rank_sync`.
///
/// The original `infinite_arena_rank_entry` declares `team_cur_kill_counts`
/// twice; both scalars are written so a native decoder stays in sync.
pub fn encode_rank_sync(
    entries: &[RankEntry],
    settle_kill_num: u32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(1597);
    out.extend(fields::encode_uleb32(entries.len()));
    for entry in entries {
        out.extend(fields::encode_u64(entry.team_id));
        out.extend(fields::encode_u64(entry.team_leader));
        out.extend(fields::encode_u32(entry.rank));
        out.extend(fields::encode_uleb32(entry.guids.len()));
        for guid in &entry.guids {
            out.extend(fields::encode_u64(*guid));
        }
        out.extend(fields::encode_uleb32(entry.names.len()));
        for name in &entry.names {
            out.extend(fields::encode_string(name)?);
        }
        out.extend(fields::encode_uleb32(entry.kill_counts.len()));
        for kills in &entry.kill_counts {
            out.extend(fields::encode_u32(*kills));
        }
        out.extend(fields::encode_u32(entry.team_kill_counts));
        out.extend(fields::encode_uleb32(entry.cur_kill_counts.len()));
        for streak in &entry.cur_kill_counts {
            out.extend(fields::encode_u32(*streak));
        }
        out.extend(fields::encode_u32(entry.team_cur_kill_counts));
        out.extend(fields::encode_u32(entry.team_cur_kill_counts));
        out.extend(fields::encode_u32(entry.team_num_of_life));
    }
    out.extend(fields::encode_u32(settle_kill_num));
    Ok(out)
}

/// Game1599 `c_infinite_arena_top_pos`.
pub fn encode_top_pos(top_start: u64, guids: &[u64], poses: &[[f32; 3]]) -> Vec<u8> {
    let mut out = message_id(1599);
    out.extend(fields::encode_u64(top_start));
    out.extend(fields::encode_uleb32(guids.len()));
    for guid in guids {
        out.extend(fields::encode_u64(*guid));
    }
    out.extend(fields::encode_uleb32(poses.len()));
    for pose in poses {
        out.extend(fields::encode_vector3(*pose));
    }
    out
}

/// Game328 `c_combat_stat { kill_cnt:uint16, dead_cnt:uint16 }` (per recipient).
pub fn encode_combat_stat(kill_cnt: u32, dead_cnt: u32) -> Vec<u8> {
    let mut out = message_id(328);
    out.extend(fields::encode_u16(kill_cnt.min(u32::from(u16::MAX)) as u16));
    out.extend(fields::encode_u16(dead_cnt.min(u32::from(u16::MAX)) as u16));
    out
}

/// Game339 `c_combat_cur_max_kill_cnt` (kill streak sound 3/5).
pub fn encode_cur_max_kill_cnt(killer_guid: u64, cur_max_kill_cnt: u32) -> Vec<u8> {
    let mut out = message_id(339);
    out.extend(fields::encode_u64(killer_guid));
    out.extend(fields::encode_u32(cur_max_kill_cnt));
    out
}

/// Game1025 `c_tank_hero_die { source:damage_source, left_time:float }`.
pub fn encode_tank_hero_die(source: DamageSource, left_time: f32) -> Vec<u8> {
    let mut out = message_id(1025);
    push_damage_source(&mut out, source);
    out.extend(fields::encode_f32(left_time));
    out
}

/// Game1026 `c_tank_die { tank_id:uint64, source:damage_source }`.
pub fn encode_tank_die(tank_id: u64, source: DamageSource) -> Vec<u8> {
    let mut out = message_id(1026);
    out.extend(fields::encode_u64(tank_id));
    push_damage_source(&mut out, source);
    out
}

/// Game1024 `c_tank_revive { tank_id:uint64 }`.
pub fn encode_tank_revive(tank_id: u64) -> Vec<u8> {
    let mut out = message_id(1024);
    out.extend(fields::encode_u64(tank_id));
    out
}

/// Game1407 `c_gameplay_state`.
pub fn encode_gameplay_state(state: u32, finish_time: f64, start_time: f64) -> Vec<u8> {
    let mut out = message_id(1407);
    out.extend(fields::encode_u32(state));
    out.extend(fields::encode_f64(finish_time));
    out.extend(fields::encode_f64(start_time));
    out
}

/// Game562 `c_io_sync_ret`, the settle carrier for every game type.
#[allow(clippy::too_many_arguments)]
pub fn encode_settle(
    match_type: u16,
    rank_data: &str,
    json_data: &str,
    extra_info: &str,
    is_reconnect: u8,
    is_punishment: u8,
    is_skip_ad: u8,
    can_see_ad: u8,
    settle_count: u32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message_id(562);
    out.extend(fields::encode_u16(match_type));
    out.extend(fields::encode_string(rank_data.as_bytes())?);
    out.extend(fields::encode_string(json_data.as_bytes())?);
    out.extend(fields::encode_string(extra_info.as_bytes())?);
    out.push(is_reconnect);
    out.push(is_punishment);
    out.push(is_skip_ad);
    out.push(can_see_ad);
    out.extend(fields::encode_u32(settle_count));
    Ok(out)
}

fn push_damage_source(out: &mut Vec<u8>, source: DamageSource) {
    out.extend(fields::encode_u64(source.player_id));
    out.extend(fields::encode_u32(source.weapon_type));
    out.extend(fields::encode_u16(source.source_type));
}

/// Client requests of the arena family. `None` means "not an arena message";
/// the caller then keeps its existing decode path.
#[derive(Clone, Debug, PartialEq)]
pub enum ArenaRequest {
    RequestSettle,
    /// 4990; decoded but not applied by this module.
    SwitchTankPlan {
        garage_type: u32,
        blueprint_idx: u32,
    },
    /// 3022.
    Revive {
        auto_select: u8,
        position: [f32; 3],
    },
    /// 3046.
    RequestReviveInfo,
}

pub const REQUEST_SETTLE_ID: u16 = 4991;
pub const REQUEST_SWITCH_TANK_PLAN_ID: u16 = 4990;
pub const REQUEST_TANK_REVIVE_ID: u16 = 3022;
pub const REQUEST_REVIVE_INFO_ID: u16 = 3046;

pub fn decode_request(id: u16, payload: &[u8]) -> Option<ArenaRequest> {
    let (request, tail) = match id {
        REQUEST_SETTLE_ID | REQUEST_REVIVE_INFO_ID => (
            if id == REQUEST_SETTLE_ID {
                ArenaRequest::RequestSettle
            } else {
                ArenaRequest::RequestReviveInfo
            },
            payload,
        ),
        REQUEST_SWITCH_TANK_PLAN_ID => {
            let (garage_type, used) = fields::read_u32(payload)?;
            let (blueprint_idx, used2) = fields::read_u32(&payload[used..])?;
            (
                ArenaRequest::SwitchTankPlan {
                    garage_type,
                    blueprint_idx,
                },
                &payload[used + used2..],
            )
        }
        REQUEST_TANK_REVIVE_ID => {
            let (auto_select, used) = fields::read_u8(payload)?;
            let (x, ux) = fields::read_f32(&payload[used..])?;
            let (y, uy) = fields::read_f32(&payload[used + ux..])?;
            let (z, uz) = fields::read_f32(&payload[used + ux + uy..])?;
            if !(x.is_finite() && y.is_finite() && z.is_finite()) || auto_select > 1 {
                return None;
            }
            (
                ArenaRequest::Revive {
                    auto_select,
                    position: [x, y, z],
                },
                &payload[used + ux + uy + uz..],
            )
        }
        _ => return None,
    };
    tail.is_empty().then_some(request)
}


