//! Real mode state machines for the private server.
//!
//! Single-tower energy rows (600-604, 611, 3013) and standard team-hunt rows
//! (612, 1100-1102, 1105, 1107, 1108) are advanced from server-authoritative
//! room state and emit the recovered native frames.
//! Their coordinates, rates, score target and respawn delay are private-server
//! policy values, not claims about the original live server.

pub mod builder;
mod capture_group;
pub mod family;
pub mod fierce_hunt;
pub mod football;
pub mod io;
pub mod machine;
pub mod multi_tower;
pub mod race;
pub mod registry;
pub mod rogue;
pub mod survive;

use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource, Revival};
use crate::arena_messages::{self, TeamVictoryInfo};
use registry::ModeRule;
use std::collections::BTreeMap;

pub const MATCH_CAPTURE_600: u16 = 600;
pub const MATCH_HUNT_612: u16 = 612;
pub const BLUE_TEAM: u8 = 1;
pub const RED_TEAM: u8 = 2;
/// One 3v3 side has three seats. A real player takes one seat and the room
/// robot squad fills only the remaining lanes.
pub const CAPTURE_SEATS_PER_TEAM: usize = 3;
pub const CAPTURE_TOWER_KEY: &str = "A";
pub const CAPTURE_RATE_PER_SECOND: f32 = 10.0;
/// 600/604 tower-bar fill rate. The client reported the point flipping too
/// fast, so this private-server row fills at half the generic capture rate.
pub const CAPTURE_3V3_PROGRESS_RATE_PER_SECOND: f32 = 5.0;
pub const CAPTURE_BATTLE_SECONDS: f64 = 600.0;
/// `info_gameplay_3v3_const.PREPARE_TIME`.
pub const CAPTURE_PREPARE_SECONDS: f64 = 10.0;
/// Private-server policy: a team that owns the tower accumulates energy on
/// this cadence. The client shows the value through Game1325; it is separate
/// from the Game1323 tower-contention percentage.
pub const ENERGY_RATE_PER_SECOND: f32 = 5.0;
/// Private-server estimate pending an observed original-server energy rate.
pub const CAPTURE_3V3_ENERGY_RATE_PER_SECOND: f32 = 0.5;
pub const HUNT_BATTLE_SECONDS: f64 = 900.0;
pub const RESPAWN_SECONDS: f32 = 10.0;
pub const HUNT_DEFAULT_SCORE_TARGET: u16 = 30;

/// The scene entrance is the real `info_scene.entrance_pos` anchor. Known
/// capture venues resolve their tower through `capture_maps`; football goals,
/// race checkpoints and multi-tower anchors use the entrance itself.
pub fn policy_mode_anchor(match_type: u16, origin: [f32; 3]) -> [f32; 3] {
    let Some(rule) = registry::get(match_type) else {
        return origin;
    };
    if rule.objective != registry::ObjectiveRule::SingleTower {
        return origin;
    }
    if let Some(tower) = crate::capture_maps::tower_for_origin(origin) {
        return tower;
    }
    origin
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticipantView {
    pub guid: u64,
    pub position: [f32; 3],
    pub entered: bool,
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ParticipantState {
    team: u8,
    kills: u32,
    deaths: u32,
    alive: bool,
    revive_at: Option<f64>,
    death_source: Option<DamageSource>,
    /// Real tower ownership flips this participant was present for. The
    /// native energy settle shows this as 占点次数; it is credited only when
    /// the single tower actually changes owner while the player is alive and
    /// inside the capture radius.
    tower_occupied: u32,
}

/// A real player's 3v3 seat. The six room-owned robots are not part of this
/// reservation, so team balance and lane ownership follow humans only and a
/// player always keeps a lane no robot occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSeat {
    pub team: u8,
    pub lane: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct CaptureState {
    tower_position: [f32; 3],
    tower_radius: f32,
    vertical_tolerance: f32,
    control: u8,
    /// Team currently filling the Game1323 bar. It differs from `control`
    /// while a challenger is recapturing an owned tower.
    contending_team: u8,
    /// Current Game1323 speed, mirrored into snapshots for late joiners.
    contend_speed: f32,
    progress: f32,
    energy_blue: f32,
    energy_red: f32,
    last_tick: f64,
    /// Current tower occupancy and the last HUD values acknowledged to
    /// clients. Only 600/604 dedupe against these; other capture rows keep
    /// their per-tick cadence.
    in_range: Vec<u64>,
    sent_in_range: Vec<u64>,
    sent_energy_blue: u32,
    sent_energy_red: u32,
    sent_control: u8,
    sent_contending: u8,
    sent_contender: u8,
    sent_speed: f32,
    sent_progress: f32,
    last_1323_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct HuntState {
    score_blue: u32,
    score_red: u32,
    target: u16,
}

/// One team's capture result. `members` carries `(guid, kills,
/// tower_occupied)` so both the settle rank list and the spectator settle
/// payload read the same per-player counters.
struct CaptureTeamRow {
    team: u8,
    energy: f32,
    kills: u32,
    members: Vec<(u64, u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModeKind {
    Capture,
    Hunt,
    Family,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeError {
    Unsupported(u16),
}

/// One live match owned by `IdentityCore` and keyed by the arena room id.
pub struct ModeMatch {
    rule: &'static ModeRule,
    kind: ModeKind,
    family: Option<Box<dyn machine::ModeStateMachine>>,
    phase: ArenaPhase,
    start_time: f64,
    finish_time: f64,
    ended_at: f64,
    participants: BTreeMap<u64, ParticipantState>,
    /// Seats taken by real players on the 3v3 rows (600/602/604).
    capture_seats: BTreeMap<u64, CaptureSeat>,
    capture: Option<CaptureState>,
    hunt: Option<HuntState>,
}

impl ModeMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        if !rule.capability.is_implemented() {
            return Err(ModeError::Unsupported(rule.match_type));
        }
        let (kind, family) = if let Some(family) = family::build(rule) {
            (ModeKind::Family, Some(family))
        } else {
            let kind = match (rule.objective, rule.scoring) {
                (
                    registry::ObjectiveRule::SingleTower,
                    registry::ScoreRule::CapturePercent { .. },
                ) => ModeKind::Capture,
                (
                    registry::ObjectiveRule::TeamDeathMatch,
                    registry::ScoreRule::TeamKills { .. },
                ) => ModeKind::Hunt,
                _ => return Err(ModeError::Unsupported(rule.match_type)),
            };
            (kind, None)
        };
        let hunt = (kind == ModeKind::Hunt).then(|| HuntState {
            score_blue: 0,
            score_red: 0,
            target: match rule.scoring {
                registry::ScoreRule::TeamKills { target } => target,
                _ => HUNT_DEFAULT_SCORE_TARGET,
            },
        });
        Ok(Self {
            rule,
            kind,
            family,
            phase: ArenaPhase::Prepare,
            start_time: 0.0,
            finish_time: 0.0,
            ended_at: 0.0,
            participants: BTreeMap::new(),
            capture_seats: BTreeMap::new(),
            capture: None,
            hunt,
        })
    }

    pub fn phase(&self) -> ArenaPhase {
        self.family
            .as_ref()
            .map_or(self.phase, |family| family.phase())
    }

    pub fn is_ended(&self) -> bool {
        self.phase() == ArenaPhase::Ended
    }

    pub fn is_started(&self) -> bool {
        self.phase() != ArenaPhase::Prepare || self.capture.is_some()
    }

    pub fn football_ball(&self) -> Option<football::FootballBallSnapshot> {
        self.family
            .as_ref()
            .and_then(|family| family.football_ball())
    }

    pub fn football_hold_ball(&mut self, guid: u64, owner: u64, pos: [f32; 3]) -> bool {
        self.family
            .as_mut()
            .is_some_and(|family| family.football_hold_ball(guid, owner, pos))
    }

    pub fn football_launch_ball(&mut self, guid: u64, owner: u64, velocity: [f32; 3]) -> bool {
        self.family
            .as_mut()
            .is_some_and(|family| family.football_launch_ball(guid, owner, velocity))
    }

    pub fn football_release_ball(&mut self, guid: u64, owner: u64) -> bool {
        self.family
            .as_mut()
            .is_some_and(|family| family.football_release_ball(guid, owner))
    }

    pub fn is_preparing_capture(&self) -> bool {
        self.phase == ArenaPhase::Prepare && self.capture.is_some()
    }

    pub fn capture_prepare_deadline(&self) -> Option<f64> {
        self.is_preparing_capture().then_some(self.start_time)
    }

    /// Adds an entering player and assigns the smaller team. A fixed team size
    /// from `info_match` bounds both sides; the room capacity remains the final
    /// admission gate.
    pub fn join(&mut self, guid: u64) -> u8 {
        if let Some(family) = self.family.as_mut() {
            return family.join(guid);
        }
        if matches!(self.rule.match_type, 600 | 602 | 604) {
            return self.join_capture(guid);
        }
        if let Some(state) = self.participants.get(&guid) {
            return state.team;
        }
        let team_size = usize::from(self.rule.team.size().max(1));
        let blue = self
            .participants
            .values()
            .filter(|state| state.team == BLUE_TEAM)
            .count();
        let red = self
            .participants
            .values()
            .filter(|state| state.team == RED_TEAM)
            .count();
        let team = if blue < team_size && blue <= red {
            BLUE_TEAM
        } else if red < team_size {
            RED_TEAM
        } else if blue <= red {
            BLUE_TEAM
        } else {
            RED_TEAM
        };
        self.participants.insert(
            guid,
            ParticipantState {
                team,
                kills: 0,
                deaths: 0,
                alive: true,
                revive_at: None,
                death_source: None,
                tower_occupied: 0,
            },
        );
        team
    }

    /// Real players balance over their own seats instead of the combined
    /// roster: six robots already occupy both sides, so counting them would
    /// always hand the next human to blue (the observed 4v3 HUD). The seat
    /// also fixes the lane that entry and both revival paths respawn on.
    fn join_capture(&mut self, guid: u64) -> u8 {
        let team = self.reserve_capture_seat(guid);
        self.participants.entry(guid).or_insert(ParticipantState {
            team,
            kills: 0,
            deaths: 0,
            alive: true,
            revive_at: None,
            death_source: None,
            tower_occupied: 0,
        });
        team
    }

    pub fn reserve_capture_seat(&mut self, guid: u64) -> u8 {
        if let Some(seat) = self.capture_seats.get(&guid) {
            return seat.team;
        }
        let seated = |seats: &BTreeMap<u64, CaptureSeat>, team: u8| {
            seats.values().filter(|seat| seat.team == team).count()
        };
        let blue = seated(&self.capture_seats, BLUE_TEAM);
        let red = seated(&self.capture_seats, RED_TEAM);
        let team = if blue < CAPTURE_SEATS_PER_TEAM && blue <= red {
            BLUE_TEAM
        } else if red < CAPTURE_SEATS_PER_TEAM {
            RED_TEAM
        } else if blue <= red {
            BLUE_TEAM
        } else {
            RED_TEAM
        };
        let lane = (0..CAPTURE_SEATS_PER_TEAM as u8)
            .find(|lane| {
                !self
                    .capture_seats
                    .values()
                    .any(|seat| seat.team == team && seat.lane == *lane)
            })
            .unwrap_or(0);
        self.capture_seats.insert(guid, CaptureSeat { team, lane });
        team
    }

    /// `(team, lane)` of one real player's 3v3 seat. Robots have no seat.
    pub fn capture_seat(&self, guid: u64) -> Option<(u8, u8)> {
        self.capture_seats
            .get(&guid)
            .map(|seat| (seat.team, seat.lane))
    }

    /// Lanes on `team` already owned by real players. The room robot squad
    /// skips exactly these slots.
    pub fn capture_human_lanes(&self, team: u8) -> Vec<u8> {
        self.capture_seats
            .iter()
            .filter(|(guid, seat)| seat.team == team && self.participants.contains_key(*guid))
            .map(|(_, seat)| seat.lane)
            .collect()
    }

    /// Reserve one explicit team. The capture rooms use this for the six
    /// room-owned robots so their native `robot_attr.team_id` and the mode
    /// roster stay identical.
    pub fn join_team(&mut self, guid: u64, team: u8) {
        if self.family.is_some() {
            self.join(guid);
            return;
        }
        let team = if team == RED_TEAM {
            RED_TEAM
        } else {
            BLUE_TEAM
        };
        self.participants.entry(guid).or_insert(ParticipantState {
            team,
            kills: 0,
            deaths: 0,
            alive: true,
            revive_at: None,
            death_source: None,
            tower_occupied: 0,
        });
    }

    pub fn remove(&mut self, guid: u64) {
        if let Some(family) = self.family.as_mut() {
            family.leave(guid);
            return;
        }
        self.capture_seats.remove(&guid);
        self.participants.remove(&guid);
    }

    pub fn participant_alive(&self, guid: u64) -> Option<bool> {
        if let Some(family) = self.family.as_ref() {
            return family.roster().fighter(guid).map(|fighter| fighter.alive);
        }
        self.participants.get(&guid).map(|state| state.alive)
    }

    pub fn capture_death_state(&self, guid: u64) -> Option<(DamageSource, f64)> {
        if self.kind != ModeKind::Capture {
            return None;
        }
        let state = self.participants.get(&guid)?;
        Some((state.death_source?, state.revive_at?))
    }

    pub fn participant_team(&self, guid: u64) -> Option<u8> {
        if matches!(self.rule.team, registry::TeamRule::Solo) {
            return None;
        }
        if let Some(family) = self.family.as_ref() {
            return family.roster().team(guid);
        }
        self.participants.get(&guid).map(|state| state.team)
    }

    /// Starts on the first scene acknowledgement. `tower_position` is the
    /// private-server policy anchor for 600 (the scene origin plus a policy
    /// offset); 612 ignores it.
    pub fn start(&mut self, now: f64, tower_position: [f32; 3]) -> ArenaTick {
        if let Some(family) = self.family.as_mut() {
            return family.start(now, tower_position);
        }
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        let preparing = matches!(self.rule.match_type, 600 | 602 | 604);
        self.phase = if preparing {
            ArenaPhase::Prepare
        } else {
            ArenaPhase::Running
        };
        self.start_time = now
            + if preparing {
                CAPTURE_PREPARE_SECONDS
            } else {
                0.0
            };
        let duration = if self.rule.time.limit_seconds == 0 {
            match self.kind {
                ModeKind::Capture => CAPTURE_BATTLE_SECONDS,
                ModeKind::Hunt => HUNT_BATTLE_SECONDS,
                ModeKind::Family => 0.0,
            }
        } else {
            f64::from(self.rule.time.limit_seconds)
        };
        self.finish_time = self.start_time + duration;
        let mut tick = ArenaTick::default();
        tick.frames.push(ArenaFrame {
            to: None,
            body: crate::arena_infinite::encode_gameplay_state(
                if preparing {
                    1
                } else {
                    crate::arena_infinite::GAMEPLAY_START_STATE
                },
                if preparing {
                    self.start_time
                } else {
                    self.finish_time
                },
                now,
            ),
        });
        if preparing {
            tick.frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_prepare_finish_hint(1, self.start_time),
            });
        }
        if self.kind == ModeKind::Capture {
            let layout = self
                .rule
                .scene
                .and_then(crate::capture_maps::map)
                .expect("capture maps provide the tower/range table");
            self.capture = Some(CaptureState {
                tower_position,
                tower_radius: layout.tower_radius,
                vertical_tolerance: layout.vertical_tolerance,
                control: 0,
                contending_team: 0,
                contend_speed: 0.0,
                progress: 0.0,
                energy_blue: 0.0,
                energy_red: 0.0,
                last_tick: self.start_time,
                in_range: Vec::new(),
                sent_in_range: Vec::new(),
                sent_energy_blue: 0,
                sent_energy_red: 0,
                sent_control: 0,
                sent_contending: 0,
                sent_contender: 0,
                sent_speed: 0.0,
                sent_progress: 0.0,
                last_1323_at: now,
            });
            tick.frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_create_occupy_area(
                    &[CAPTURE_TOWER_KEY],
                    &[tower_position],
                )
                .expect("constant occupy key"),
            });
            tick.frames.extend(self.capture_ui_frames(None));
        }
        tick
    }

    pub fn rejoin(&mut self, guid: u64, tower_position: [f32; 3]) -> ArenaTick {
        if let Some(family) = self.family.as_mut() {
            return family.rejoin(guid, tower_position);
        }
        let mut tick = ArenaTick::default();
        if self.phase == ArenaPhase::Prepare && self.capture.is_none() {
            return tick;
        }
        if self.phase == ArenaPhase::Prepare {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: crate::arena_infinite::encode_gameplay_state(
                    1,
                    self.start_time,
                    self.start_time - CAPTURE_PREPARE_SECONDS,
                ),
            });
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: arena_messages::encode_prepare_finish_hint(1, self.start_time),
            });
        }
        if self.kind == ModeKind::Capture {
            // A late joiner or rejoin during live capture needs the running
            // battle clock; without it the HUD keeps the preparation panel.
            if self.phase == ArenaPhase::Running {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_infinite::encode_gameplay_state(
                        crate::arena_infinite::GAMEPLAY_START_STATE,
                        self.finish_time,
                        self.start_time,
                    ),
                });
            }
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: arena_messages::encode_create_occupy_area(
                    &[CAPTURE_TOWER_KEY],
                    &[tower_position],
                )
                .expect("constant occupy key"),
            });
            tick.frames.extend(self.capture_ui_frames(Some(guid)));
        } else if self.phase == ArenaPhase::Running {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: crate::arena_infinite::encode_gameplay_state(
                    crate::arena_infinite::GAMEPLAY_START_STATE,
                    self.finish_time,
                    self.start_time,
                ),
            });
            if let Some(state) = self.participants.get(&guid) {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_infinite::encode_combat_stat(state.kills, state.deaths),
                });
            }
        }
        tick
    }

    pub fn tick(&mut self, now: f64, participants: &[ParticipantView]) -> ArenaTick {
        if let Some(family) = self.family.as_mut() {
            let mut tick = family.tick(now, participants);
            self.append_final_broadcast(&mut tick);
            return tick;
        }
        let mut tick = ArenaTick::default();
        if self.phase == ArenaPhase::Prepare && self.capture.is_some() && now >= self.start_time {
            self.phase = ArenaPhase::Running;
            tick.frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_gameplay_start(self.finish_time),
            });
            tick.frames.push(ArenaFrame {
                to: None,
                body: crate::arena_infinite::encode_gameplay_state(
                    crate::arena_infinite::GAMEPLAY_START_STATE,
                    self.finish_time,
                    self.start_time,
                ),
            });
        }
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        let due: Vec<u64> = self
            .participants
            .iter()
            .filter(|(_, state)| !state.alive && state.revive_at.is_some_and(|at| at <= now))
            .map(|(guid, _)| *guid)
            .collect();
        for guid in due {
            let mut revived = self.revive_now(guid);
            tick.frames.append(&mut revived.frames);
            tick.revivals.append(&mut revived.revivals);
        }
        if self.kind == ModeKind::Capture {
            let mut frames = self.tick_capture(now, participants);
            tick.frames.append(&mut frames);
            if self.phase == ArenaPhase::Ended {
                tick.ended = true;
            }
        }
        if now >= self.finish_time && self.phase == ArenaPhase::Running {
            let mut ended = self.finish(now);
            tick.frames.append(&mut ended.frames);
            tick.ended = true;
        }
        tick
    }

    fn tick_capture(&mut self, now: f64, participants: &[ParticipantView]) -> Vec<ArenaFrame> {
        let target = match self.rule.scoring {
            registry::ScoreRule::CapturePercent { target } => f32::from(target),
            _ => 100.0,
        };
        let Some(capture) = self.capture.as_mut() else {
            return Vec::new();
        };
        let dt = (now - capture.last_tick).max(0.0) as f32;
        capture.last_tick = now;
        let planar_vertical = matches!(self.rule.match_type, 600 | 602 | 603 | 604)
            .then_some(capture.vertical_tolerance);
        let mut blue = Vec::new();
        let mut red = Vec::new();
        for participant in participants {
            if !participant.entered || !participant.alive {
                continue;
            }
            let Some(state) = self.participants.get(&participant.guid) else {
                continue;
            };
            if !state.alive
                || !inside_tower(
                    participant.position,
                    capture.tower_position,
                    capture.tower_radius,
                    planar_vertical,
                )
            {
                continue;
            }
            match state.team {
                BLUE_TEAM => blue.push(participant.guid),
                RED_TEAM => red.push(participant.guid),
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
        let previous = capture.control;
        let contested = !blue.is_empty() && !red.is_empty();
        let majority_capture = matches!(self.rule.match_type, 600 | 602 | 604);
        // 600/604 advance by headcount inside the tower: one team alone uses
        // the normal rate, the larger side advances at half rate when both
        // teams are present, and equal sides freeze. Other capture rows keep
        // the original exclusive-team rule.
        let (advancing, rate_scale) = if majority_capture {
            match (blue.len(), red.len()) {
                (blue_count, 0) if blue_count > 0 => (Some(BLUE_TEAM), 1.0),
                (0, red_count) if red_count > 0 => (Some(RED_TEAM), 1.0),
                (blue_count, red_count) if blue_count > red_count => (Some(BLUE_TEAM), 0.5),
                (blue_count, red_count) if red_count > blue_count => (Some(RED_TEAM), 0.5),
                _ => (None, 0.0),
            }
        } else {
            (contender, 1.0)
        };
        let progress_rate = if majority_capture {
            CAPTURE_3V3_PROGRESS_RATE_PER_SECOND
        } else {
            CAPTURE_RATE_PER_SECOND
        };
        // Game1323 is the tower capture/recapture bar only. A neutral point
        // fills from 0 for the present team; an owned point fills from 0 again
        // for the challenging team and switches ownership at 100. Another team
        // taking over restarts the bar, both teams on the point pause it, and
        // accumulated Game1325 energy is never reset.
        if let Some(team) = advancing {
            if capture.control != team {
                if capture.contending_team != team {
                    capture.contending_team = team;
                    capture.progress = 0.0;
                }
                capture.progress = (capture.progress + progress_rate * rate_scale * dt).min(target);
                if capture.progress >= target {
                    capture.control = team;
                    capture.progress = 0.0;
                    capture.contending_team = 0;
                    // 占点次数 comes from the real ownership flip only: the
                    // alive in-circle members of the team that just took the
                    // point are credited, nothing is inferred per tick.
                    let credited = if team == BLUE_TEAM { &blue } else { &red };
                    for guid in credited {
                        if let Some(state) = self.participants.get_mut(guid) {
                            state.tower_occupied = state.tower_occupied.saturating_add(1);
                        }
                    }
                }
            } else {
                capture.progress = 0.0;
                capture.contending_team = 0;
            }
        }
        // Game1325 is the owned team's accumulated victory energy. For
        // 600/604 an owner with the headcount advantage keeps collecting
        // (half rate while enemies are present); equal or outnumbered owners
        // stop, and an empty tower keeps the owner's full rate. Other rows keep
        // the original "no enemy in the area" rule.
        if let Some(owner) = Some(capture.control).filter(|team| *team != 0) {
            let enemy_present = if owner == BLUE_TEAM {
                !red.is_empty()
            } else {
                !blue.is_empty()
            };
            let energy_scale = if majority_capture {
                let owners = if owner == BLUE_TEAM {
                    blue.len()
                } else {
                    red.len()
                };
                let enemies = if owner == BLUE_TEAM {
                    red.len()
                } else {
                    blue.len()
                };
                if owners > enemies {
                    if enemies == 0 { 1.0 } else { 0.5 }
                } else if owners == 0 && enemies == 0 {
                    1.0
                } else {
                    0.0
                }
            } else if !contested && !enemy_present {
                1.0
            } else {
                0.0
            };
            if energy_scale > 0.0 {
                let energy = if owner == BLUE_TEAM {
                    &mut capture.energy_blue
                } else {
                    &mut capture.energy_red
                };
                let rate = if majority_capture {
                    CAPTURE_3V3_ENERGY_RATE_PER_SECOND
                } else {
                    ENERGY_RATE_PER_SECOND
                };
                *energy = (*energy + rate * energy_scale * dt).min(target);
            }
        }
        let progress = capture.progress;
        let control = capture.control;
        let contending = capture.contending_team;
        let paused_contest = if majority_capture {
            !blue.is_empty() && !red.is_empty() && blue.len() == red.len()
        } else {
            contested
        };
        let speed = if advancing.is_some() {
            progress_rate * rate_scale
        } else if paused_contest {
            0.5
        } else {
            0.0
        };
        capture.contend_speed = speed;
        capture.in_range = blue.into_iter().chain(red).collect();
        let contender_key = contender.unwrap_or(0);
        let energy_blue = capture.energy_blue.round().clamp(0.0, 100.0) as u32;
        let energy_red = capture.energy_red.round().clamp(0.0, 100.0) as u32;
        let signature_changed = control != capture.sent_control
            || contending != capture.sent_contending
            || contender_key != capture.sent_contender
            || (speed - capture.sent_speed).abs() > f32::EPSILON;
        let send_guids = !majority_capture || capture.in_range != capture.sent_in_range;
        let send_progress = !majority_capture
            || signature_changed
            || ((progress - capture.sent_progress).abs() > f32::EPSILON
                && now - capture.last_1323_at >= 0.1);
        let send_energy = !majority_capture
            || energy_blue != capture.sent_energy_blue
            || energy_red != capture.sent_energy_red
            || control != capture.sent_control;
        let mut frames = Vec::new();
        if send_guids {
            frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_occupy_guids(CAPTURE_TOWER_KEY, &capture.in_range)
                    .expect("constant occupy key"),
            });
        }
        if send_progress {
            frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_occupy_progress(
                    CAPTURE_TOWER_KEY,
                    u64::from(contending),
                    progress,
                    speed,
                )
                .expect("constant occupy key"),
            });
            capture.sent_contending = contending;
            capture.sent_contender = contender_key;
            capture.sent_speed = speed;
            capture.sent_progress = progress;
            capture.last_1323_at = now;
            capture.sent_control = control;
        }
        if control != previous {
            frames.push(ArenaFrame {
                to: None,
                body: arena_messages::encode_occupy_owner(CAPTURE_TOWER_KEY, u64::from(control))
                    .expect("constant occupy key"),
            });
        }
        if send_energy {
            frames.push(ArenaFrame {
                to: None,
                body: victory_frame(control, capture.energy_blue, capture.energy_red),
            });
            capture.sent_energy_blue = energy_blue;
            capture.sent_energy_red = energy_red;
            capture.sent_control = control;
        }
        if send_guids {
            capture.sent_in_range = capture.in_range.clone();
        }
        if capture.energy_blue >= target || capture.energy_red >= target {
            let mut ended = self.finish(now);
            frames.append(&mut ended.frames);
        }
        frames
    }

    fn capture_ui_frames(&self, to: Option<u64>) -> Vec<ArenaFrame> {
        let Some(capture) = self.capture.as_ref() else {
            return Vec::new();
        };
        let frames = vec![
            ArenaFrame {
                to,
                body: arena_messages::encode_occupy_guids(CAPTURE_TOWER_KEY, &capture.in_range)
                    .expect("constant occupy key"),
            },
            ArenaFrame {
                to,
                body: arena_messages::encode_occupy_progress(
                    CAPTURE_TOWER_KEY,
                    u64::from(capture.contending_team),
                    capture.progress,
                    capture.contend_speed,
                )
                .expect("constant occupy key"),
            },
            ArenaFrame {
                to,
                body: arena_messages::encode_occupy_owner(
                    CAPTURE_TOWER_KEY,
                    u64::from(capture.control),
                )
                .expect("constant occupy key"),
            },
            ArenaFrame {
                to,
                body: victory_frame(capture.control, capture.energy_blue, capture.energy_red),
            },
        ];
        frames
    }

    /// Return confirmation only when this mode actually increments the
    /// attacker's own kill counter for this death.
    pub fn record_death_with_kill_confirmation(
        &mut self,
        victim: u64,
        killer: u64,
        source: DamageSource,
        now: f64,
    ) -> (ArenaTick, bool) {
        let kills = |mode: &Self| {
            if let Some(family) = mode.family.as_ref() {
                family.roster().fighter(killer).map(|fighter| fighter.kills)
            } else {
                mode.participants.get(&killer).map(|state| state.kills)
            }
        };
        let before = kills(self);
        let tick = self.record_death(victim, killer, source, now);
        let confirmed = before.zip(kills(self)).is_some_and(|(old, new)| new > old);
        (tick, confirmed)
    }

    pub fn record_death(
        &mut self,
        victim: u64,
        killer: u64,
        source: DamageSource,
        now: f64,
    ) -> ArenaTick {
        if let Some(family) = self.family.as_mut() {
            let mut tick = family.record_death(victim, killer, source, now);
            self.append_final_broadcast(&mut tick);
            return tick;
        }
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running || !self.participants.contains_key(&victim) {
            return tick;
        }
        if self
            .participants
            .get(&victim)
            .is_some_and(|state| !state.alive)
        {
            return tick;
        }
        let killer_team = self.participants.get(&killer).map(|state| state.team);
        let victim_team = self.participants.get(&victim).map(|state| state.team);
        {
            let state = self.participants.get_mut(&victim).expect("checked above");
            state.deaths = state.deaths.saturating_add(1);
            state.alive = false;
            state.revive_at = Some(now + f64::from(RESPAWN_SECONDS));
            state.death_source = Some(source);
        }
        if let Some(killer_state) = self.participants.get_mut(&killer)
            && killer != victim
            && Some(killer_state.team) != victim_team
        {
            killer_state.kills = killer_state.kills.saturating_add(1);
        }
        if let Some(hunt) = self.hunt.as_mut()
            && killer != victim
            && let Some(killer_team) = killer_team
            && Some(killer_team) != victim_team
        {
            match killer_team {
                BLUE_TEAM => hunt.score_blue = hunt.score_blue.saturating_add(1),
                RED_TEAM => hunt.score_red = hunt.score_red.saturating_add(1),
                _ => {}
            }
        }
        for guid in self.participants.keys().copied().collect::<Vec<_>>() {
            tick.frames.push(ArenaFrame {
                to: Some(guid),
                body: if guid == victim {
                    crate::arena_infinite::encode_tank_hero_die(source, RESPAWN_SECONDS)
                } else {
                    crate::arena_infinite::encode_tank_die(victim, source)
                },
            });
            if let Some(state) = self.participants.get(&guid) {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_infinite::encode_combat_stat(state.kills, state.deaths),
                });
            }
        }
        let reached = self.hunt.as_ref().is_some_and(|hunt| {
            hunt.score_blue >= u32::from(hunt.target) || hunt.score_red >= u32::from(hunt.target)
        });
        if reached {
            let mut ended = self.finish(now);
            tick.frames.append(&mut ended.frames);
            tick.ended = true;
        }
        tick
    }

    /// Builder `s_create_build_block` is the only placement event in this
    /// server that names a real placed entity. Other families ignore it.
    pub fn record_block(&mut self, guid: u64, block_id: u64, now: f64) -> ArenaTick {
        let mut tick = self
            .family
            .as_mut()
            .map_or_else(ArenaTick::default, |family| {
                family.record_block(guid, block_id, now)
            });
        self.append_final_broadcast(&mut tick);
        tick
    }

    pub fn revive(&mut self, guid: u64, now: f64) -> ArenaTick {
        if self.phase != ArenaPhase::Running {
            return ArenaTick::default();
        }
        let Some(state) = self.participants.get(&guid) else {
            return ArenaTick::default();
        };
        if state.alive || state.revive_at.is_some_and(|at| at > now) {
            return ArenaTick::default();
        }
        self.revive_now(guid)
    }

    fn revive_now(&mut self, guid: u64) -> ArenaTick {
        let Some(state) = self.participants.get_mut(&guid) else {
            return ArenaTick::default();
        };
        state.alive = true;
        state.revive_at = None;
        state.death_source = None;
        let mut tick = ArenaTick::default();
        tick.frames.push(ArenaFrame {
            to: None,
            body: crate::arena_infinite::encode_tank_revive(guid),
        });
        tick.frames.push(ArenaFrame {
            to: Some(guid),
            body: crate::arena_infinite::encode_combat_stat(state.kills, state.deaths),
        });
        tick.revivals.push(Revival { guid, spawn: None });
        tick
    }

    fn finish(&mut self, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase == ArenaPhase::Ended {
            return tick;
        }
        self.phase = ArenaPhase::Ended;
        self.ended_at = now;
        tick.ended = true;
        // The 3v3 settle panel starts its countdown from the 1407 end time.
        // Capture can settle before the scheduled limit (energy 100), so send
        // the real end instant there; other modes keep their scheduled time.
        let end_time = if self.capture.is_some() {
            now
        } else {
            self.finish_time
        };
        tick.frames.push(ArenaFrame {
            to: None,
            body: crate::arena_infinite::encode_gameplay_state(
                crate::arena_infinite::GAMEPLAY_END_STATE,
                end_time,
                self.start_time,
            ),
        });
        if let Some(capture) = self.capture.as_ref() {
            if matches!(self.rule.match_type, 600 | 602 | 604) {
                tick.frames.push(ArenaFrame {
                    to: None,
                    body: arena_messages::encode_occupy_guids(CAPTURE_TOWER_KEY, &capture.in_range)
                        .expect("constant occupy key"),
                });
                tick.frames.push(ArenaFrame {
                    to: None,
                    body: arena_messages::encode_occupy_progress(
                        CAPTURE_TOWER_KEY,
                        u64::from(capture.contending_team),
                        capture.progress,
                        capture.contend_speed,
                    )
                    .expect("constant occupy key"),
                });
                tick.frames.push(ArenaFrame {
                    to: None,
                    body: arena_messages::encode_occupy_owner(
                        CAPTURE_TOWER_KEY,
                        u64::from(capture.control),
                    )
                    .expect("constant occupy key"),
                });
            }
            tick.frames.push(ArenaFrame {
                to: None,
                body: victory_frame(capture.control, capture.energy_blue, capture.energy_red),
            });
        }
        let rank_data = self.rank_json();
        for guid in self.participants.keys().copied().collect::<Vec<_>>() {
            if let Ok(body) = crate::arena_infinite::encode_settle(
                self.rule.match_type,
                &rank_data,
                "{}",
                "{}",
                0,
                0,
                0,
                0,
                0,
            ) {
                tick.frames.push(ArenaFrame {
                    to: Some(guid),
                    body,
                });
            }
        }
        tick
    }

    fn append_final_broadcast(&self, tick: &mut ArenaTick) {
        if tick.ended
            && let Some(family) = self.family.as_ref()
        {
            tick.frames.extend(family.broadcast_frames());
        }
    }

    fn rank_json(&self) -> String {
        if let Some(family) = self.family.as_ref() {
            return family.rank_json();
        }
        if self.capture.is_some() {
            return self.capture_rank_json();
        }
        let mut rows = Vec::new();
        for team in [BLUE_TEAM, RED_TEAM] {
            let members: Vec<_> = self
                .participants
                .iter()
                .filter(|(_, state)| state.team == team)
                .collect();
            if members.is_empty() {
                continue;
            }
            let guids: Vec<u64> = members.iter().map(|(guid, _)| **guid).collect();
            let kills: u32 = members.iter().map(|(_, state)| state.kills).sum();
            let progress = if let Some(capture) = self.capture.as_ref() {
                let energy = if team == BLUE_TEAM {
                    capture.energy_blue
                } else {
                    capture.energy_red
                };
                energy.round() as u32
            } else if self.hunt.is_some() {
                if team == BLUE_TEAM {
                    self.hunt.as_ref().unwrap().score_blue
                } else {
                    self.hunt.as_ref().unwrap().score_red
                }
            } else {
                0
            };
            rows.push(serde_json::json!({
                "team_id": team,
                "team_leader": guids.first().copied().unwrap_or_default(),
                "rank": rows.len() + 1,
                "guids": guids,
                "kill_cnt": kills,
                "score": progress,
                "progress": progress,
                "extra_data": "{}",
            }));
        }
        serde_json::Value::Array(rows).to_string()
    }

    /// 600/604 settle rows. `settle_common_panel` reads `guids` and
    /// `is_victory` from the row containing the local player, then indexes
    /// `extra_data[str(guid)]["assist_cnt" / "kill_cnt"]`. The 3v3 panel also
    /// uses `data["is_victory"]` for its win/lose animation, so every row
    /// carries it and rows are ordered by the real captured energy.
    fn capture_rank_json(&self) -> String {
        let Some((winner, teams)) = self.capture_team_rows() else {
            return "[]".to_string();
        };
        let mut rows = Vec::with_capacity(teams.len());
        for row in &teams {
            let guids: Vec<u64> = row.members.iter().map(|(guid, _, _)| *guid).collect();
            let extra: serde_json::Map<String, serde_json::Value> = row
                .members
                .iter()
                .map(|(guid, kills, occupied)| {
                    (
                        guid.to_string(),
                        serde_json::json!({
                            "kill_cnt": kills,
                            "assist_cnt": 0,
                            "contend_cnt": occupied,
                        }),
                    )
                })
                .collect();
            rows.push(serde_json::json!({
                "team_id": row.team,
                "team_leader": guids.first().copied().unwrap_or_default(),
                "rank": teams.iter().filter(|entry| entry.energy > row.energy).count() + 1,
                "guids": guids,
                "kill_cnt": row.kills,
                "score": row.energy.round() as u32,
                "progress": row.energy.round() as u32,
                "is_victory": winner == Some(row.team),
                "extra_data": serde_json::Value::Object(extra).to_string(),
            }));
        }
        serde_json::Value::Array(rows).to_string()
    }

    /// One ended capture result: the team rows sorted by captured energy and
    /// the winner that policy implies. The 600/604 settle rank list and the
    /// native 1470 spectator payload both read this, so the panel and the
    /// spectator cannot disagree about the winner, team score or per-player
    /// kills/占点次数.
    fn capture_team_rows(&self) -> Option<(Option<u8>, Vec<CaptureTeamRow>)> {
        let capture = self.capture.as_ref()?;
        let mut teams: Vec<(u8, f32)> = [BLUE_TEAM, RED_TEAM]
            .into_iter()
            .filter(|team| self.participants.values().any(|state| state.team == *team))
            .map(|team| {
                let energy = if team == BLUE_TEAM {
                    capture.energy_blue
                } else {
                    capture.energy_red
                };
                (team, energy)
            })
            .collect();
        teams.sort_by(|a, b| b.1.total_cmp(&a.1));
        let winner = match teams.as_slice() {
            [(team, _)] => Some(*team),
            [(team, top), (_, second), ..] if top > second => Some(*team),
            _ => None,
        };
        let rows = teams
            .into_iter()
            .map(|(team, energy)| {
                let members: Vec<(u64, u32, u32)> = self
                    .participants
                    .iter()
                    .filter(|(_, state)| state.team == team)
                    .map(|(guid, state)| (*guid, state.kills, state.tower_occupied))
                    .collect();
                let kills = members.iter().map(|(_, kills, _)| *kills).sum();
                CaptureTeamRow {
                    team,
                    energy,
                    kills,
                    members,
                }
            })
            .collect();
        Some((winner, rows))
    }

    /// Native Game1470 `c_sync_common_spectator_settle` payload for
    /// 600/602/604. `spectator_settle_panel.set_settle_data` reads
    /// `data_template == "energy"`, `win_team` and
    /// `player_settle_data[{guid,team_id,score,kill_cnt,tower_occupied}]`.
    /// The capture rules score teams, not individuals, so each member's
    /// `score` is that team's captured energy; `kill_cnt` and
    /// `tower_occupied` are the participant's own counters.
    pub fn capture_settle_data(&self) -> Option<serde_json::Value> {
        let (winner, teams) = self.capture_team_rows()?;
        let mut players = Vec::new();
        for row in &teams {
            let score = row.energy.round() as u32;
            for (guid, kills, occupied) in &row.members {
                players.push(serde_json::json!({
                    "guid": guid,
                    "team_id": row.team,
                    "score": score,
                    "kill_cnt": kills,
                    "tower_occupied": occupied,
                }));
            }
        }
        Some(serde_json::json!({
            "data_template": "energy",
            "win_team": winner.unwrap_or(0),
            "player_settle_data": players,
        }))
    }

    /// The live single-tower objective for the robot runtime. `owner_team` is
    /// 0 while neutral and 1/2 after Game1326 ownership sync.
    pub fn capture_objective(&self) -> Option<([f32; 3], f32, u8)> {
        self.capture
            .as_ref()
            .map(|state| (state.tower_position, state.tower_radius, state.control))
    }

}

fn inside_tower(
    position: [f32; 3],
    tower: [f32; 3],
    radius: f32,
    planar_vertical: Option<f32>,
) -> bool {
    let dx = position[0] - tower[0];
    let dz = position[2] - tower[2];
    let planar = dx * dx + dz * dz <= radius * radius;
    match planar_vertical {
        Some(vertical) => planar && (position[1] - tower[1]).abs() <= vertical,
        None => {
            let dy = position[1] - tower[1];
            dx * dx + dy * dy + dz * dz <= radius * radius
        }
    }
}

fn victory_frame(control: u8, energy_blue: f32, energy_red: f32) -> Vec<u8> {
    let values = [BLUE_TEAM, RED_TEAM]
        .into_iter()
        .map(|team| TeamVictoryInfo {
            team_id: u16::from(team),
            progress: if team == BLUE_TEAM {
                energy_blue.round().clamp(0.0, 100.0) as u32
            } else {
                energy_red.round().clamp(0.0, 100.0) as u32
            },
            tower_in_control: u16::from(control == team),
        })
        .collect::<Vec<_>>();
    arena_messages::encode_team_victory_info(&values)
}


