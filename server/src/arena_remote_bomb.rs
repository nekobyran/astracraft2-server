//! Room-owned launch and control state for the 3111030 remote bomb.
//!
//! The static skill has no `start_action`. Selecting the same-numbered
//! `emit_3111030` and `tank.DATA[3111030]` rows is a private-server mapping,
//! not an observed native action chain. That tank row contains the real 1041
//! wheeled core; the catalog supplies its HP and mass. The recovered 30-second
//! skill persistence is used as a private control timeout, without an
//! automatic explosion. The recovered emitter force is interpreted as launch
//! speed, and 300 scene units/s² is the existing private projectile gravity.
//!
//! Flight reuses the project's `MunitionEngine` and scene sweep. A public
//! reference for server-side segment collision is id Software's Quake III
//! implementation at https://github.com/id-Software/Quake-III-Arena/blob/master/code/game/g_missile.c
//! (GPL-2.0). No source was copied. The caller supplies a scene snapshot that
//! excludes the owner. No native blast radius, damage, muzzle socket, or
//! unobserved action is added.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::arena::combat::{
    BlockHealth, CombatCatalog, CombatRequest, EquippedWeapon, grid_position_key,
};
use crate::arena::{ArenaMember, volley};
use crate::arena_messages::{self, EmitterCreate, EmitterDestroyReason};
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{
    MunitionEngine, MunitionError, MunitionEvent, MunitionId, MunitionKind, MunitionOrigin,
    MunitionSpec, OutOfRange, SceneSweep, SweepTarget,
};
use crate::trial_messages::{BlueprintBlock, BlueprintData, TankUpdateSource};
use crate::{fields, wire};

const WEAPON_TYPE: u32 = 3_111_030;
const ROBOT_TYPE: u32 = 3_111_030;
const ROBOT_CORE: u32 = 1041;
const ACTION: &str = "emit_3111030";
const PRIVATE_GRAVITY: f32 = 300.0;

#[derive(Debug)]
pub(crate) enum RemoteBombError {
    WrongWeapon,
    MissingEmitter,
    MissingLifetime,
    MissingBarrel,
    InvalidBarrel,
    MissingRobotBlueprint,
    MissingRobotCore,
    InvalidRobotHealth,
    OwnerAlreadyControlling,
    NoControl,
    WrongScene,
    WrongTarget,
    Expired,
    InvalidPose,
    NonMonotonicTime,
    Munition(MunitionError),
    Encoding(fields::FieldError),
}

impl From<MunitionError> for RemoteBombError {
    fn from(error: MunitionError) -> Self {
        Self::Munition(error)
    }
}

impl From<fields::FieldError> for RemoteBombError {
    fn from(error: fields::FieldError) -> Self {
        Self::Encoding(error)
    }
}

pub(crate) fn manages(weapon_type: u32) -> bool {
    weapon_type == WEAPON_TYPE
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FlightEndKind {
    Contact {
        normal: Option<[f32; 3]>,
        target: Option<SweepTarget>,
    },
    Expired,
    OutOfRange(OutOfRange),
    Cancelled,
}

#[derive(Debug, PartialEq)]
pub(crate) struct FlightEnd {
    pub scene_id: u64,
    pub owner: u64,
    pub source_block: u64,
    pub projectile_guid: u64,
    pub team: u32,
    pub garage_mode: u32,
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub control_duration: Duration,
    pub kind: FlightEndKind,
}

impl FlightEnd {
    /// Game510 is broadcast whether the flight reached a deployment point or
    /// was cancelled. Contact/expiry never supplies an HP-damage event.
    pub(crate) fn removal_frame(&self) -> Vec<u8> {
        let reason = if matches!(self.kind, FlightEndKind::Contact { .. }) {
            EmitterDestroyReason::Hit
        } else {
            EmitterDestroyReason::Removed
        };
        arena_messages::delete_emitter(self.projectile_guid, WEAPON_TYPE, reason)
    }
}

pub(crate) struct FlightTick {
    pub pose: ClientSnapshot,
    /// Present only once. Contact and expiry may be passed to `deploy`.
    pub end: Option<FlightEnd>,
}

pub(crate) struct RemoteBombFlight {
    scene_id: u64,
    owner: u64,
    source_block: u64,
    projectile_guid: u64,
    team: u32,
    garage_mode: u32,
    direction: [f32; 3],
    control_duration: Duration,
    engine: MunitionEngine,
    munition_id: MunitionId,
    pose: ClientSnapshot,
    remaining: Duration,
    last_tick: Instant,
    finished: bool,
}

fn positive_f32(value: Option<f64>) -> Option<f32> {
    let value = value? as f32;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// Prepare after the ordinary caller has authenticated the owner, equipped
/// block and skill request. The caller commits this only when the shared
/// cooldown accepts the cast and keeps one launch/control per owner.
pub(crate) fn prepare(
    scene_id: u64,
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    team: u32,
    now: Instant,
) -> Result<(RemoteBombFlight, [Vec<u8>; 2]), RemoteBombError> {
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        extra_kwargs,
    } = request
    else {
        return Err(RemoteBombError::WrongWeapon);
    };
    let owner = member.player.id.get() as u64;
    if scene_id == 0
        || owner == 0
        || *tank_guid != owner
        || *block_guid != block.id
        || weapon.block_guid != block.id
        || block.block_type != WEAPON_TYPE
        || weapon.weapon_type_id != WEAPON_TYPE
        || weapon.config.skill_type.as_deref() != Some("skill_robot_bomb")
    {
        return Err(RemoteBombError::WrongWeapon);
    }
    let row = catalog
        .actions
        .get(ACTION)
        .ok_or(RemoteBombError::MissingEmitter)?;
    if row.get("template").and_then(serde_json::Value::as_str) != Some("emit")
        || row
            .get("client_perform")
            .and_then(serde_json::Value::as_u64)
            != Some(0)
    {
        return Err(RemoteBombError::MissingEmitter);
    }
    let speed = positive_f32(row.get("force").and_then(serde_json::Value::as_f64))
        .ok_or(RemoteBombError::MissingEmitter)?;
    let max_range = positive_f32(row.get("max_distance").and_then(serde_json::Value::as_f64))
        .ok_or(RemoteBombError::MissingEmitter)?;
    let lifetime = positive_f32(row.get("lasting_time").and_then(serde_json::Value::as_f64))
        .and_then(|value| Duration::try_from_secs_f32(value).ok())
        .ok_or(RemoteBombError::MissingLifetime)?;
    let control_duration = weapon
        .config
        .persist_time
        .filter(|value| value.is_finite() && *value > 0.0)
        .and_then(|value| Duration::try_from_secs_f32(value).ok())
        .ok_or(RemoteBombError::MissingLifetime)?;
    let barrel = member
        .barrels
        .get(&block.id)
        .ok_or(RemoteBombError::MissingBarrel)?;
    let index = usize::try_from(barrel.selected).map_err(|_| RemoteBombError::InvalidBarrel)?;
    let position = *barrel
        .positions
        .get(index)
        .ok_or(RemoteBombError::InvalidBarrel)?;
    let raw = *barrel
        .directions
        .get(index)
        .ok_or(RemoteBombError::InvalidBarrel)?;
    let grid = <[i16; 3]>::try_from(block.position.as_slice())
        .map(grid_position_key)
        .map_err(|_| RemoteBombError::InvalidBarrel)?;
    let mount = volley::block_world_position(member.snapshot, grid);
    let offset = (0..3)
        .map(|axis| (position[axis] - mount[axis]).powi(2))
        .sum::<f32>();
    let length = raw.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
    if !offset.is_finite() || offset > 50.0_f32.powi(2) || !length.is_finite() || length < 1e-4 {
        return Err(RemoteBombError::InvalidBarrel);
    }
    let direction = raw.map(|axis| axis / length);
    let projectile_guid = crate::world::next_entity_guid();
    let pose = ClientSnapshot {
        frame_cnt: member.snapshot.frame_cnt,
        pos: position,
        rotation: volley::player_emitter_rotation(direction),
        velocity: direction.map(|axis| axis * speed),
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    let origin = MunitionOrigin {
        owner,
        team,
        weapon: u64::from(WEAPON_TYPE),
        block: block.id,
    };
    let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
    let (munition_id, _) = engine.fire(
        origin,
        MunitionSpec {
            kind: MunitionKind::MortarArc,
            speed,
            gravity: PRIVATE_GRAVITY,
            max_range,
            lifetime: lifetime.as_secs_f32(),
            friendly_fire: true,
            ..MunitionSpec::NONE
        },
        position,
        direction,
        None,
    )?;
    let extra = volley::player_emitter_extra(
        extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool),
    );
    let create = arena_messages::create_emitter(&EmitterCreate {
        guid: projectile_guid,
        owner_id: owner,
        weapon_id: block.id,
        weapon_type: WEAPON_TYPE,
        skin_type: crate::arena_skills::block_skin_type(&member.plan, block.id),
        action_type_id: ACTION.as_bytes(),
        combat_type: -1,
        pos: pose.pos,
        rot: pose.rotation,
        extra_args: &extra,
    })?;
    let frame = arena_messages::physics_full(projectile_guid, &pose);
    Ok((
        RemoteBombFlight {
            scene_id,
            owner,
            source_block: block.id,
            projectile_guid,
            team,
            garage_mode: crate::blueprints::garage_mode(member.plan.id),
            direction,
            control_duration,
            engine,
            munition_id,
            pose,
            remaining: lifetime,
            last_tick: now,
            finished: false,
        },
        [create, frame],
    ))
}

impl RemoteBombFlight {
    pub(crate) fn owner(&self) -> u64 {
        self.owner
    }

    pub(crate) fn source_block(&self) -> u64 {
        self.source_block
    }

    pub(crate) fn frame_cnt(&self) -> u32 {
        self.pose.frame_cnt
    }

    pub(crate) fn projectile_guid(&self) -> u64 {
        self.projectile_guid
    }

    fn finish(&mut self, position: [f32; 3], kind: FlightEndKind) -> FlightEnd {
        self.finished = true;
        self.pose.pos = position;
        self.pose.velocity = [0.0; 3];
        FlightEnd {
            scene_id: self.scene_id,
            owner: self.owner,
            source_block: self.source_block,
            projectile_guid: self.projectile_guid,
            team: self.team,
            garage_mode: self.garage_mode,
            position,
            direction: self.direction,
            control_duration: self.control_duration,
            kind,
        }
    }

    /// The scene must exclude the owner and represent this room's current
    /// tanks. Contact with terrain, a tank or a shield ends this flight.
    pub(crate) fn advance(
        &mut self,
        scene: &dyn SceneSweep,
        now: Instant,
        frame_cnt: u32,
    ) -> Result<FlightTick, RemoteBombError> {
        if self.finished {
            return Ok(FlightTick {
                pose: self.pose,
                end: None,
            });
        }
        let elapsed = now
            .checked_duration_since(self.last_tick)
            .ok_or(RemoteBombError::NonMonotonicTime)?;
        self.last_tick = now;
        let step = elapsed.min(self.remaining);
        self.remaining = self.remaining.saturating_sub(step);
        let mut terminal = None;
        for event in self.engine.advance(step.as_secs_f32(), scene) {
            terminal = match event {
                MunitionEvent::Collision {
                    point,
                    normal,
                    target,
                    ..
                } => Some((
                    point,
                    FlightEndKind::Contact {
                        normal: Some(normal),
                        target,
                    },
                )),
                MunitionEvent::Landed { point, .. } => Some((
                    point,
                    FlightEndKind::Contact {
                        normal: None,
                        target: None,
                    },
                )),
                MunitionEvent::Expired { point, .. } => Some((point, FlightEndKind::Expired)),
                MunitionEvent::OutOfRange { point, reason, .. } => {
                    Some((point, FlightEndKind::OutOfRange(reason)))
                }
                _ => None,
            };
            if terminal.is_some() {
                break;
            }
        }
        if terminal.is_none() {
            let snapshot = self
                .engine
                .snapshots()
                .find(|item| item.id == self.munition_id)
                .ok_or(RemoteBombError::MissingEmitter)?;
            self.pose.pos = snapshot.position;
            self.pose.velocity = snapshot.velocity;
            if self.remaining.is_zero() {
                terminal = Some((self.pose.pos, FlightEndKind::Expired));
            }
        }
        self.pose.frame_cnt = frame_cnt;
        let end = terminal.map(|(position, kind)| self.finish(position, kind));
        Ok(FlightTick {
            pose: self.pose,
            end,
        })
    }

    /// Owner departure or round cleanup removes a flight without deploying it.
    pub(crate) fn cancel(&mut self) -> Option<FlightEnd> {
        (!self.finished).then(|| self.finish(self.pose.pos, FlightEndKind::Cancelled))
    }
}

pub(crate) struct ControlledBomb {
    pub scene_id: u64,
    pub owner: u64,
    pub source_block: u64,
    pub robot_guid: u64,
    pub robot_block: u64,
    pub team: u32,
    pub collision_id: u32,
    pub garage_mode: u32,
    pub plan: BlueprintData,
    pub health: BTreeMap<u32, BlockHealth>,
    pub pose: ClientSnapshot,
    pub expires_at: Instant,
}

pub(crate) struct DeployFrames {
    /// Game540, 1000, 110 and 545, for every entered room member.
    pub broadcast: [Vec<u8>; 4],
    /// Game511 switches only the owner's local controller.
    pub owner: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlEndReason {
    Detonated,
    Expired,
    OwnerLeft,
    Destroyed,
    RoundEnded,
}

pub(crate) struct ControlEnd {
    pub bomb: ControlledBomb,
    pub reason: ControlEndReason,
}

pub(crate) struct RemoteCoreHit {
    pub robot: u64,
    pub block_hash: u32,
    pub before_hp: u16,
    pub after_hp: u16,
    pub max_hp: u16,
    pub end: Option<ControlEnd>,
}

fn robot_pair_frame(id: u16, first: u64, second: u64) -> Vec<u8> {
    let mut frame = wire::encode_message_id(id).expect("fixed robot control message id");
    frame.extend(fields::encode_u64(first));
    frame.extend(fields::encode_u64(second));
    frame
}

impl ControlEnd {
    /// The client's Game512 handler destroys `robot_guid` and clears the
    /// control relation associated with the original module block.
    pub(crate) fn removal_frame(&self) -> Vec<u8> {
        robot_pair_frame(512, self.bomb.robot_guid, self.bomb.source_block)
    }
}

#[derive(Default)]
pub(crate) struct RoomRemoteBombs {
    owners: BTreeMap<u64, ControlledBomb>,
}

impl RoomRemoteBombs {
    pub(crate) fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }

    /// The caller must also prevent a second cast while a flight is active.
    pub(crate) fn contains_owner(&self, owner: u64) -> bool {
        self.owners.contains_key(&owner)
    }

    /// Create only from a real segment contact or the emitter's timeout.
    /// The same-numbered tank row is a private mapping, not a proven link.
    pub(crate) fn deploy(
        &mut self,
        end: FlightEnd,
        catalog: &CombatCatalog,
        collision_id: u32,
        now: Instant,
    ) -> Result<DeployFrames, RemoteBombError> {
        if !matches!(
            end.kind,
            FlightEndKind::Contact { .. } | FlightEndKind::Expired
        ) {
            return Err(RemoteBombError::WrongTarget);
        }
        if self.contains_owner(end.owner) {
            return Err(RemoteBombError::OwnerAlreadyControlling);
        }
        let static_plan = crate::world::recovered_tank_blueprint(ROBOT_TYPE)
            .ok_or(RemoteBombError::MissingRobotBlueprint)?;
        let plan = crate::arena::instantiate_blueprint(&static_plan);
        let robot_block = plan
            .plan
            .iter()
            .find(|block| block.block_type == ROBOT_CORE)
            .map(|block| block.id)
            .ok_or(RemoteBombError::MissingRobotCore)?;
        let health = catalog
            .initial_health(end.garage_mode, &plan)
            .map_err(|_| RemoteBombError::InvalidRobotHealth)?;
        let mass = catalog
            .total_mass(end.garage_mode, &plan)
            .map_err(|_| RemoteBombError::InvalidRobotHealth)?;
        let expires_at = now
            .checked_add(end.control_duration)
            .ok_or(RemoteBombError::MissingLifetime)?;
        // Keep the candidate car upright. Its contact-normal orientation is
        // not recovered, so heading follows the launch's horizontal axis.
        let yaw = end.direction[0].atan2(end.direction[2]);
        let rotation = [0.0, (yaw * 0.5).sin(), 0.0, (yaw * 0.5).cos()];
        let pose = ClientSnapshot {
            frame_cnt: 0,
            pos: end.position,
            rotation,
            velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            grounded: 0,
            in_contact: 0,
        };
        let robot_guid = crate::world::next_entity_guid();
        let create = arena_messages::create_robot(
            robot_guid,
            b"remote_bomb",
            ROBOT_TYPE,
            pose.pos,
            pose.rotation,
            end.owner,
            end.team,
            collision_id,
            false,
            0, // private default; the robot skin mapping is not recovered
            0, // recovered skill ctrl_type
        )?;
        let update = arena_messages::update_tank_plan(
            robot_guid,
            &plan,
            mass,
            TankUpdateSource::Init3,
            catalog,
            end.garage_mode,
        )?;
        let full_pose = arena_messages::physics_full(robot_guid, &pose);
        let mut master = robot_pair_frame(545, robot_guid, end.owner);
        master.extend(fields::encode_u32(end.team));
        let owner_frame = robot_pair_frame(511, end.source_block, robot_guid);
        self.owners.insert(
            end.owner,
            ControlledBomb {
                scene_id: end.scene_id,
                owner: end.owner,
                source_block: end.source_block,
                robot_guid,
                robot_block,
                team: end.team,
                collision_id,
                garage_mode: end.garage_mode,
                plan,
                health,
                pose,
                expires_at,
            },
        );
        Ok(DeployFrames {
            broadcast: [create, update, full_pose, master],
            owner: owner_frame,
        })
    }

    /// Look up the active controller for Game1028, whose payload has no GUID.
    pub(crate) fn controlled(
        &self,
        scene_id: u64,
        owner: u64,
        now: Instant,
    ) -> Option<&ControlledBomb> {
        self.owners
            .get(&owner)
            .filter(|bomb| bomb.scene_id == scene_id && now < bomb.expires_at)
    }

    /// Resolve room collision or hit reports by the actual robot GUID.
    pub(crate) fn robot(&self, scene_id: u64, robot: u64) -> Option<&ControlledBomb> {
        self.owners
            .values()
            .find(|bomb| bomb.scene_id == scene_id && bomb.robot_guid == robot)
    }

    pub(crate) fn active(
        &self,
        scene_id: u64,
        now: Instant,
    ) -> impl Iterator<Item = &ControlledBomb> + '_ {
        self.owners
            .values()
            .filter(move |bomb| bomb.scene_id == scene_id && now < bomb.expires_at)
    }

    /// Only the candidate's actual 1041 core is attackable. Damage must have
    /// been computed from a server-owned shot or an already validated weapon.
    pub(crate) fn damage_core(
        &mut self,
        scene_id: u64,
        robot: u64,
        block_hash: u32,
        damage: u16,
        now: Instant,
    ) -> Option<RemoteCoreHit> {
        if damage == 0 {
            return None;
        }
        let owner = self
            .active(scene_id, now)
            .find(|bomb| bomb.robot_guid == robot)?
            .owner;
        let (hit, max_hp) = {
            let bomb = self.owners.get_mut(&owner)?;
            let block = bomb.health.get(&block_hash)?;
            if block.block_type != ROBOT_CORE || block.block_guid != bomb.robot_block {
                return None;
            }
            let max_hp = block.max_hp;
            (
                crate::arena::combat::apply_hit(&mut bomb.health, block_hash, damage)?,
                max_hp,
            )
        };
        let end = if hit.is_destroyed() {
            self.remove_robot(scene_id, robot)
        } else {
            None
        };
        Some(RemoteCoreHit {
            robot,
            block_hash,
            before_hp: hit.before_hp,
            after_hp: hit.after_hp,
            max_hp,
            end,
        })
    }

    /// Game1025 carries a target GUID and must address the owned robot.
    pub(crate) fn permits_input(
        &self,
        scene_id: u64,
        owner: u64,
        robot: u64,
        now: Instant,
    ) -> bool {
        self.controlled(scene_id, owner, now)
            .is_some_and(|bomb| bomb.robot_guid == robot)
    }

    /// Route the controlling client's native Game1028 pose to the robot, not
    /// its parked owner. The returned Game108 is for the other room members.
    pub(crate) fn update_pose(
        &mut self,
        scene_id: u64,
        owner: u64,
        pose: ClientSnapshot,
        now: Instant,
    ) -> Result<Vec<u8>, RemoteBombError> {
        let bomb = self
            .owners
            .get_mut(&owner)
            .ok_or(RemoteBombError::NoControl)?;
        if bomb.scene_id != scene_id {
            return Err(RemoteBombError::WrongScene);
        }
        if now >= bomb.expires_at {
            return Err(RemoteBombError::Expired);
        }
        if !pose
            .pos
            .iter()
            .chain(pose.rotation.iter())
            .chain(pose.velocity.iter())
            .chain(pose.angular_velocity.iter())
            .all(|value| value.is_finite())
        {
            return Err(RemoteBombError::InvalidPose);
        }
        bomb.pose = pose;
        Ok(arena_messages::physics(bomb.robot_guid, &bomb.pose))
    }

    /// Accept the native 5041 only for the active controller's actual 1041
    /// block. `Detonated` is an event, not a fabricated damage calculation.
    pub(crate) fn detonate(
        &mut self,
        scene_id: u64,
        owner: u64,
        robot: u64,
        block: u64,
        now: Instant,
    ) -> Result<ControlEnd, RemoteBombError> {
        let bomb = self.owners.get(&owner).ok_or(RemoteBombError::NoControl)?;
        if bomb.scene_id != scene_id {
            return Err(RemoteBombError::WrongScene);
        }
        if now >= bomb.expires_at {
            return Err(RemoteBombError::Expired);
        }
        if bomb.robot_guid != robot || bomb.robot_block != block {
            return Err(RemoteBombError::WrongTarget);
        }
        let bomb = self.owners.remove(&owner).expect("owner checked above");
        Ok(ControlEnd {
            bomb,
            reason: ControlEndReason::Detonated,
        })
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Vec<ControlEnd> {
        let owners: Vec<u64> = self
            .owners
            .iter()
            .filter(|(_, bomb)| now >= bomb.expires_at)
            .map(|(&owner, _)| owner)
            .collect();
        owners
            .into_iter()
            .filter_map(|owner| self.owners.remove(&owner))
            .map(|bomb| ControlEnd {
                bomb,
                reason: ControlEndReason::Expired,
            })
            .collect()
    }

    pub(crate) fn remove_owner(&mut self, scene_id: u64, owner: u64) -> Option<ControlEnd> {
        if self.owners.get(&owner)?.scene_id != scene_id {
            return None;
        }
        self.owners.remove(&owner).map(|bomb| ControlEnd {
            bomb,
            reason: ControlEndReason::OwnerLeft,
        })
    }

    pub(crate) fn remove_robot(&mut self, scene_id: u64, robot: u64) -> Option<ControlEnd> {
        let owner = self
            .owners
            .iter()
            .find(|(_, bomb)| bomb.scene_id == scene_id && bomb.robot_guid == robot)
            .map(|(&owner, _)| owner)?;
        self.owners.remove(&owner).map(|bomb| ControlEnd {
            bomb,
            reason: ControlEndReason::Destroyed,
        })
    }

    pub(crate) fn clear_round(&mut self) -> Vec<ControlEnd> {
        std::mem::take(&mut self.owners)
            .into_values()
            .map(|bomb| ControlEnd {
                bomb,
                reason: ControlEndReason::RoundEnded,
            })
            .collect()
    }
}


