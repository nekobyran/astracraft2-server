//! Football family.
//!
//! Rules are taken from `info_football_party_config`: the default goal target is
//! `win_5` (5) and the default length is `length_5` (300 s). Ball size and
//! pickup geometry come from `info_gameplay_football_const.BALL_SIZE`. The
//! scene-authored goal trigger coordinates are not present in the static tables,
//! so the goal distance is an explicitly labelled private-server policy.

use super::machine::ModeStateMachine;
use super::machine::{self, BLUE_TEAM, RED_TEAM, inside_radius, score_frame};
use super::{ModeError, ParticipantView};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, ArenaTick, DamageSource};
use crate::identity::modes::registry::ModeRule;
use std::collections::BTreeMap;

pub const FOOTBALL_DEFAULT_TARGET: u16 = 5;
pub const FOOTBALL_DEFAULT_SECONDS: f64 = 300.0;
pub const FOOTBALL_BALL_SIZE: f32 = 25.0;
pub const FOOTBALL_PICKUP_RADIUS: f32 = FOOTBALL_BALL_SIZE;
pub const FOOTBALL_GOAL_DISTANCE: f32 = 900.0;
pub const FOOTBALL_GOAL_HALF_WIDTH: f32 = 220.0;
pub const FOOTBALL_GOAL_HEIGHT: f32 = 220.0;
pub const FOOTBALL_RESPAWN_SECONDS: f32 = 5.0;
/// `info_gameplay_football_const.FOOTBALL_PICHING_TYPE`.
pub const FOOTBALL_BALL_TYPE: u32 = 3001;
const BALL_GRAVITY: f32 = 300.0;
const BALL_DAMPING: f32 = 0.1;
const BALL_RESTITUTION: f32 = 0.5;
const BALL_FRICTION: f32 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FootballBallSnapshot {
    pub guid: u64,
    pub pos: [f32; 3],
    pub velocity: [f32; 3],
}

pub struct FootballMatch {
    rule: &'static ModeRule,
    phase: ArenaPhase,
    roster: machine::Roster,
    start_time: f64,
    finish_time: f64,
    anchor: [f32; 3],
    ball: [f32; 3],
    ball_guid: Option<u64>,
    ball_velocity: [f32; 3],
    ball_frame: u32,
    last_ball_frame: u32,
    last_tick: f64,
    ball_dirty: bool,
    ball_in_flight: bool,
    pickup_armed: bool,
    carrier: Option<u64>,
    gravity_holder: Option<u64>,
    last_touch_team: Option<u8>,
    scores: BTreeMap<u8, u32>,
    target: u16,
    game_length: f64,
}

impl FootballMatch {
    pub fn new(rule: &'static ModeRule) -> Result<Self, ModeError> {
        Ok(Self {
            rule,
            phase: ArenaPhase::Prepare,
            roster: machine::Roster::new(),
            start_time: 0.0,
            finish_time: 0.0,
            anchor: [0.0; 3],
            ball: [0.0; 3],
            ball_guid: None,
            ball_velocity: [0.0; 3],
            ball_frame: 0,
            last_ball_frame: 0,
            last_tick: 0.0,
            ball_dirty: false,
            ball_in_flight: false,
            pickup_armed: false,
            carrier: None,
            gravity_holder: None,
            last_touch_team: None,
            scores: [(BLUE_TEAM, 0), (RED_TEAM, 0)].into_iter().collect(),
            target: FOOTBALL_DEFAULT_TARGET,
            game_length: FOOTBALL_DEFAULT_SECONDS,
        })
    }

    pub fn score(&self, team: u8) -> u32 {
        self.scores.get(&team).copied().unwrap_or(0)
    }

    pub fn ball(&self) -> [f32; 3] {
        self.ball
    }

    fn reset_ball(&mut self) {
        self.ball = self.anchor;
        self.ball_velocity = [0.0; 3];
        self.ball_in_flight = false;
        // The current room spawns the first player at the same anchor. Require
        // separation before a proximity pickup so entry does not own the ball.
        self.pickup_armed = false;
        self.carrier = None;
        self.gravity_holder = None;
        self.last_touch_team = None;
        self.ball_dirty = true;
    }

    fn ball_pose(&self) -> crate::client_gameplay::ClientSnapshot {
        crate::client_gameplay::ClientSnapshot {
            frame_cnt: self.ball_frame,
            pos: self.ball,
            rotation: [0.0, 0.0, 0.0, 1.0],
            velocity: self.ball_velocity,
            angular_velocity: [0.0; 3],
            grounded: u8::from(self.ball[1] <= self.anchor[1]),
            in_contact: 0,
        }
    }

    fn create_ball(&self) -> Option<Vec<u8>> {
        let guid = self.ball_guid?;
        let mut body = crate::wire::encode_message_id(2155).expect("constant original message ID");
        body.extend(crate::fields::encode_u64(guid));
        body.extend(crate::fields::encode_vector3(self.ball));
        body.extend(crate::fields::encode_u32(FOOTBALL_BALL_TYPE));
        Some(body)
    }

    fn ball_frames(&self, recipient: Option<u64>) -> Vec<ArenaFrame> {
        let Some((guid, body)) = self.ball_guid.zip(self.create_ball()) else {
            return Vec::new();
        };
        vec![
            ArenaFrame {
                to: recipient,
                body,
            },
            ArenaFrame {
                to: recipient,
                body: crate::arena_messages::physics_full(guid, &self.ball_pose()),
            },
        ]
    }

    /// Ball gravity and material constants come from `info_ball[3001]`.
    /// The flat plane through the private-server spawn is an approximation.
    fn advance_ball(&mut self, dt: f32) {
        if !self.ball_in_flight || dt <= 0.0 {
            return;
        }
        let floor = self.anchor[1];
        let grounded = self.ball[1] <= floor && self.ball_velocity[1] <= 0.0;
        if grounded {
            self.ball[1] = floor;
            self.ball_velocity[1] = 0.0;
            let speed = self.ball_velocity[0].hypot(self.ball_velocity[2]);
            if speed > 0.0 {
                let remaining = (speed - BALL_FRICTION * BALL_GRAVITY * dt).max(0.0) / speed;
                self.ball_velocity[0] *= remaining;
                self.ball_velocity[2] *= remaining;
            }
        } else {
            self.ball[1] += self.ball_velocity[1] * dt - 0.5 * BALL_GRAVITY * dt * dt;
            self.ball_velocity[1] -= BALL_GRAVITY * dt;
            if self.ball[1] <= floor {
                self.ball[1] = floor;
                let bounce = -self.ball_velocity[1] * BALL_RESTITUTION;
                self.ball_velocity[1] = if bounce > BALL_GRAVITY * dt {
                    bounce
                } else {
                    0.0
                };
            }
        }
        let damping = (-BALL_DAMPING * dt).exp();
        self.ball_velocity[0] *= damping;
        self.ball_velocity[2] *= damping;
        self.ball[0] += self.ball_velocity[0] * dt;
        self.ball[2] += self.ball_velocity[2] * dt;
        self.ball_in_flight = self.ball_velocity != [0.0; 3];
        self.ball_dirty = true;
    }

    fn red_goal(&self) -> [f32; 3] {
        [
            self.anchor[0],
            self.anchor[1],
            self.anchor[2] + FOOTBALL_GOAL_DISTANCE,
        ]
    }

    fn blue_goal(&self) -> [f32; 3] {
        [
            self.anchor[0],
            self.anchor[1],
            self.anchor[2] - FOOTBALL_GOAL_DISTANCE,
        ]
    }

    fn in_goal(&self, position: [f32; 3], attacking_team: u8) -> bool {
        let goal = if attacking_team == BLUE_TEAM {
            self.red_goal()
        } else {
            self.blue_goal()
        };
        (position[0] - goal[0]).abs() <= FOOTBALL_GOAL_HALF_WIDTH
            && (position[1] - goal[1]).abs() <= FOOTBALL_GOAL_HEIGHT
            && inside_radius(
                [position[0], 0.0, position[2]],
                [goal[0], 0.0, goal[2]],
                80.0,
            )
    }

    fn show_score(&self) -> ArenaFrame {
        score_frame(&[
            (BLUE_TEAM, self.score(BLUE_TEAM)),
            (RED_TEAM, self.score(RED_TEAM)),
        ])
    }

    fn score_goal(&mut self, team: u8, now: f64) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        let entry = self.scores.entry(team).or_default();
        *entry = entry.saturating_add(1);
        self.reset_ball();
        tick.frames.push(self.show_score());
        if self.score(team) >= u32::from(self.target) {
            let settled = self.settle(now);
            tick.frames.extend(settled.frames);
            tick.ended = true;
        }
        tick
    }

    /// Direct goal event for a resolved ball trigger outside the positional
    /// tick. Returns no frames outside a running match, and a goal cannot be
    /// applied twice to the same carried-ball position because the ball resets.
    pub fn record_goal(&mut self, team: u8, now: f64) -> ArenaTick {
        self.score_goal(team, now)
    }
}

impl machine::ModeStateMachine for FootballMatch {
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
        self.roster.join_alternating(guid)
    }

    fn leave(&mut self, guid: u64) {
        self.roster.leave(guid);
        if self.carrier == Some(guid) {
            self.reset_ball();
        } else if self.gravity_holder == Some(guid) {
            self.gravity_holder = None;
            self.ball_velocity = [0.0; 3];
            self.pickup_armed = false;
            self.ball_dirty = true;
        }
    }

    fn start(&mut self, now: f64, anchor: [f32; 3]) -> ArenaTick {
        if self.phase != ArenaPhase::Prepare {
            return ArenaTick::default();
        }
        self.phase = ArenaPhase::Running;
        self.start_time = now;
        self.anchor = anchor;
        self.ball_guid = Some(crate::world::next_entity_guid());
        self.ball_frame = 0;
        self.last_ball_frame = 0;
        self.last_tick = now;
        self.reset_ball();
        let (finish_time, mut tick) = machine::start_tick(now, self.game_length);
        self.finish_time = finish_time;
        tick.frames.extend(self.ball_frames(None));
        self.ball_dirty = false;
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
        tick.frames.extend(self.ball_frames(Some(guid)));
        tick.frames.push(self.show_score());
        tick
    }

    fn football_ball(&self) -> Option<FootballBallSnapshot> {
        if self.phase != ArenaPhase::Running || self.carrier.is_some() {
            return None;
        }
        Some(FootballBallSnapshot {
            guid: self.ball_guid?,
            pos: self.ball,
            velocity: self.ball_velocity,
        })
    }

    fn football_hold_ball(&mut self, guid: u64, owner: u64, pos: [f32; 3]) -> bool {
        if self.phase != ArenaPhase::Running
            || self.ball_guid != Some(guid)
            || self.carrier.is_some()
            || !self.roster.is_alive(owner)
            || self.gravity_holder.is_some_and(|current| current != owner)
            || !pos.iter().all(|value| value.is_finite())
        {
            return false;
        }
        self.gravity_holder = Some(owner);
        self.last_touch_team = self.roster.team(owner);
        self.ball = pos;
        self.ball_velocity = [0.0; 3];
        self.ball_in_flight = false;
        self.pickup_armed = false;
        self.ball_dirty = true;
        true
    }

    fn football_launch_ball(&mut self, guid: u64, owner: u64, velocity: [f32; 3]) -> bool {
        if self.phase != ArenaPhase::Running
            || self.ball_guid != Some(guid)
            || self.gravity_holder != Some(owner)
            || !velocity.iter().all(|value| value.is_finite())
        {
            return false;
        }
        self.gravity_holder = None;
        self.ball_velocity = velocity;
        self.ball_in_flight = velocity != [0.0; 3];
        self.pickup_armed = false;
        self.ball_dirty = true;
        true
    }

    fn football_release_ball(&mut self, guid: u64, owner: u64) -> bool {
        if self.phase != ArenaPhase::Running
            || self.ball_guid != Some(guid)
            || self.gravity_holder != Some(owner)
        {
            return false;
        }
        self.gravity_holder = None;
        self.ball_velocity = [0.0; 3];
        self.pickup_armed = false;
        self.ball_dirty = true;
        true
    }

    fn tick(&mut self, now: f64, participants: &[ParticipantView]) -> ArenaTick {
        let mut tick = ArenaTick::default();
        if self.phase != ArenaPhase::Running {
            return tick;
        }
        tick = machine::revive_due_tick(&mut self.roster, now);
        self.ball_frame = self.ball_frame.wrapping_add(1);
        let dt = (now - self.last_tick).max(0.0) as f32;
        self.last_tick = self.last_tick.max(now);
        self.advance_ball(dt);
        if !self.pickup_armed
            && participants.iter().all(|participant| {
                !participant.entered
                    || !participant.alive
                    || !inside_radius(participant.position, self.ball, FOOTBALL_PICKUP_RADIUS)
            })
        {
            self.pickup_armed = true;
        }
        for participant in participants {
            if !participant.entered || !participant.alive || !self.roster.is_alive(participant.guid)
            {
                continue;
            }
            match self.carrier {
                None => {
                    if self.pickup_armed
                        && self.gravity_holder.is_none()
                        && !self.ball_in_flight
                        && inside_radius(participant.position, self.ball, FOOTBALL_PICKUP_RADIUS)
                    {
                        self.carrier = Some(participant.guid);
                        self.ball = participant.position;
                        self.last_touch_team = self.roster.team(participant.guid);
                        self.ball_dirty = true;
                    }
                }
                Some(carrier) if carrier == participant.guid => {
                    if !inside_radius(participant.position, self.ball, FOOTBALL_PICKUP_RADIUS) {
                        self.carrier = None;
                        self.pickup_armed = false;
                        continue;
                    }
                    if self.ball != participant.position {
                        self.ball = participant.position;
                        self.ball_dirty = true;
                    }
                    let Some(team) = self.roster.team(participant.guid) else {
                        continue;
                    };
                    if self.in_goal(participant.position, team) {
                        let mut goal = self.score_goal(team, now);
                        tick.frames.append(&mut goal.frames);
                        tick.ended |= goal.ended;
                        if self.phase == ArenaPhase::Ended {
                            return tick;
                        }
                    }
                }
                _ => {}
            }
        }
        if self.carrier.is_none()
            && let Some(team) = self.last_touch_team
            && self.in_goal(self.ball, team)
        {
            let mut goal = self.score_goal(team, now);
            tick.frames.append(&mut goal.frames);
            tick.ended |= goal.ended;
        }
        if self.ball_dirty
            && let Some(guid) = self.ball_guid
        {
            let interval = self.ball_frame.wrapping_sub(self.last_ball_frame).min(255) as u8;
            tick.frames.push(ArenaFrame {
                to: None,
                body: crate::arena_messages::physics_interval(guid, &self.ball_pose(), interval),
            });
            self.last_ball_frame = self.ball_frame;
            self.ball_dirty = false;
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
            || !self.roster.mark_dead(victim, now, FOOTBALL_RESPAWN_SECONDS)
        {
            return tick;
        }
        self.roster.record_kill(killer, victim);
        tick.frames.extend(machine::death_frames(
            &self.roster,
            victim,
            source,
            FOOTBALL_RESPAWN_SECONDS,
        ));
        if self.carrier == Some(victim) {
            self.reset_ball();
        } else if self.gravity_holder == Some(victim) {
            self.gravity_holder = None;
            self.ball_velocity = [0.0; 3];
            self.pickup_armed = false;
            self.ball_dirty = true;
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


