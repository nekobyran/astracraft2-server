//! Room-local balloon projectile and attachment candidate for 3511010.
//!
//! The emitter is client-performed. The room supplies an admitted, unique
//! projectile id and relays `BalloonLaunch` using the existing action channel.
//! This module independently checks each sphere sweep before emitting Game380
//! attachment data, and expires attachments with Game397. The caller owns
//! fuel advancement, network delivery and the `PlacedSkills` ledger.
//! The held-weapon cadence is the existing private-server 250 ms pulse rule;
//! no original-server interval is established by the available evidence.
//!
//! The original rows supply projectile radius 10, range 150, lifetime 10 s,
//! muzzle speed 200 and the summon 2/9 lifetime and HP. Range is interpreted
//! as scene units here. Selecting summon 2, placing its attachment at the
//! collision point relative to the target pose and allowing five independent
//! attachments per target are private-server choices. No target HP damage is
//! inferred. Unknown builder shapes are not treated as known obstacles.
//!
//! Geometry uses the existing Parry dependency (Apache-2.0),
//! <https://github.com/dimforge/parry/blob/master/crates/parry3d/examples/solid_ray_cast3d.rs>.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use parry3d_f64::math::{Pose, Rotation, Vector};
use parry3d_f64::query::{ShapeCastOptions, ShapeCastStatus, cast_shapes};
use parry3d_f64::shape::{Ball, Cuboid, Shape};

use super::bomb_plane_flight::{alive, hostile, known_step};
use super::{CombatCatalog, EquipmentControl, grid_position_key};
use crate::arena::volley::{BLOCK_SIZE, block_world_position};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_skills::{PlacedItem, PlacedKind, PlacedSkills};
use crate::client_gameplay::ClientSnapshot;
use crate::{arena_messages, fields, wire};

const SUMMON_ID: u32 = 2;
const SUMMON_HP: f32 = 300.0;
const ATTACH_LIFETIME: Duration = Duration::from_secs(5);
const MAX_PER_TARGET: usize = 5;
const PULSE_INTERVAL: Duration = Duration::from_millis(250);

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == 3_511_010 && matches!(weapon_type, 3_511_010 | 3_511_011)
}

/// The room owns these emissions and impacts. Do not relay or settle their
/// client-reported copies through the generic Game1033 path.
pub(crate) fn owns_report(block_type: u32, weapon_type: u32, action: &[u8]) -> bool {
    manages(block_type, weapon_type)
        && (matches!(action, b"emit_3511010" | b"emit_3511011")
            || action.starts_with(b"damage_")
            || action.starts_with(b"balloon_attach_")
            || action == b"attr_subshield_3511010")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BalloonError {
    InvalidEmitter,
    InvalidConfig,
    DuplicateProjectile,
    OutsideScene,
    CollisionQuery,
    NonMonotonicTime,
}

pub(crate) struct BalloonLaunch {
    pub projectile_guid: u64,
    pub owner_guid: u64,
    pub block_guid: u64,
    pub block_hash: u32,
    pub weapon_type: u32,
    pub skin_type: u32,
    pub action_name: &'static str,
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    pub speed: f32,
    pub emit_force: f32,
    pub radius: f32,
    pub range: f32,
    pub lifetime: Duration,
}

impl BalloonLaunch {
    /// The client chooses its animated model socket. The validated aim is
    /// sent in the same vector shape used by the existing mortar actions.
    pub(crate) fn presentation(&self) -> Result<Vec<u8>, fields::FieldError> {
        use super::raycast::{pack, session, vector};
        arena_messages::combat_action(&super::ActionRecord {
            action_type: self.action_name.as_bytes().to_vec(),
            attacker: self.owner_guid,
            block_guid: self.block_guid,
            emit_guid: 0,
            target: 0,
            session: session(),
            extra_args: pack(vec![
                ("barrel_idx".into(), 0_u32.into()),
                ("block_type".into(), 3_511_010_u32.into()),
                ("weapon_type".into(), self.weapon_type.into()),
                ("weapon_hash".into(), self.block_hash.into()),
                ("skin_type".into(), self.skin_type.into()),
                ("pos".into(), vector(self.origin)),
                ("weapon_pos".into(), vector(self.origin)),
                ("shoot_dir".into(), vector(self.direction)),
            ]),
            data: pack(vec![
                ("pos".into(), vector(self.origin)),
                ("dir".into(), vector(self.direction)),
                (
                    "force".into(),
                    vector(self.direction.map(|axis| axis * self.emit_force * 10.0)),
                ),
            ]),
        })
    }
}

pub(crate) struct BalloonCreated {
    pub frame: ArenaFrame,
    pub placed: PlacedItem,
    pub target_guid: u64,
}

pub(crate) struct BalloonRemoved {
    pub guid: u64,
    pub frame: ArenaFrame,
}

/// Feed one entry into the existing robot force queue once per physics tick.
pub(crate) struct BalloonBotForce {
    pub guid: u64,
    pub world_force: [f32; 3],
}

/// The existing ordinary-shield path consumes this proven one-point attribute.
pub(crate) struct BalloonShieldHit {
    pub attacker: u64,
    pub weapon_type: u32,
    pub target: u64,
    pub block_hash: u32,
    pub position: [f32; 3],
    pub damage: u16,
}

#[derive(Default)]
pub(crate) struct BalloonOutput {
    pub created: Vec<BalloonCreated>,
    pub removed: Vec<BalloonRemoved>,
    pub finished: Vec<u64>,
    pub robot_forces: Vec<BalloonBotForce>,
    pub shield_hits: Vec<BalloonShieldHit>,
    pub issues: Vec<(u64, BalloonError)>,
}

struct Flight {
    owner_guid: u64,
    block_guid: u64,
    weapon_type: u32,
    skin_type: u32,
    position: [f32; 3],
    direction: [f32; 3],
    speed: f32,
    radius: f32,
    range: f32,
    travelled: f32,
    last_tick: Instant,
    expires_at: Instant,
}

struct Attachment {
    guid: u64,
    owner_guid: u64,
    target_guid: u64,
    weapon_type: u32,
    skin_type: u32,
    local_pos: [f32; 3],
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct RoomBalloonBombs {
    held: BTreeMap<(MemberId, u64), BalloonHold>,
    flights: BTreeMap<u64, Flight>,
    attachments: BTreeMap<u64, Attachment>,
}

struct BalloonHold {
    owner_guid: u64,
    next_pulse: Instant,
    last_issue: Option<BalloonError>,
}

#[derive(Clone, Copy)]
enum Target {
    Scene,
    Building,
    Member {
        ticket: MemberId,
        guid: u64,
        hash: u32,
    },
    Bot {
        guid: u64,
        hash: u32,
    },
}

#[derive(Clone, Copy)]
struct Collision {
    distance: f32,
    point: [f32; 3],
    target: Target,
}

impl Target {
    fn priority(self) -> u8 {
        match self {
            Self::Scene => 0,
            Self::Building => 1,
            _ => 2,
        }
    }
}

fn rotation(snapshot: ClientSnapshot) -> Option<Rotation> {
    if !snapshot
        .pos
        .iter()
        .chain(snapshot.rotation.iter())
        .all(|v| v.is_finite())
    {
        return None;
    }
    let [x, y, z, w] = snapshot.rotation.map(f64::from);
    let length = (x * x + y * y + z * z + w * w).sqrt();
    Some(if length <= f64::from(f32::EPSILON) {
        Rotation::IDENTITY
    } else {
        Rotation::from_xyzw(x / length, y / length, z / length, w / length)
    })
}

fn cell_pose(snapshot: ClientSnapshot, hash: u32) -> Option<Pose> {
    let rot = rotation(snapshot)?;
    let center = block_world_position(snapshot, hash);
    center.iter().all(|v| v.is_finite()).then(|| {
        Pose::from_parts(
            Vector::new(
                f64::from(center[0]),
                f64::from(center[1]),
                f64::from(center[2]),
            ),
            rot,
        )
    })
}

fn local_point(snapshot: ClientSnapshot, world: [f32; 3]) -> Option<[f32; 3]> {
    let rotation = rotation(snapshot)?;
    let delta = Vector::new(
        f64::from(world[0] - snapshot.pos[0]),
        f64::from(world[1] - snapshot.pos[1]),
        f64::from(world[2] - snapshot.pos[2]),
    );
    let local = rotation.inverse() * delta;
    let point = [local.x as f32, local.y as f32, local.z as f32];
    point.iter().all(|value| value.is_finite()).then_some(point)
}

fn world_point(snapshot: ClientSnapshot, local: [f32; 3]) -> Option<[f32; 3]> {
    let rotation = rotation(snapshot)?;
    let relative = rotation
        * Vector::new(
            f64::from(local[0]),
            f64::from(local[1]),
            f64::from(local[2]),
        );
    let point = [
        snapshot.pos[0] + relative.x as f32,
        snapshot.pos[1] + relative.y as f32,
        snapshot.pos[2] + relative.z as f32,
    ];
    point.iter().all(|value| value.is_finite()).then_some(point)
}

fn target_snapshot(room: &ArenaRoom, guid: u64) -> Option<ClientSnapshot> {
    if !alive(room, guid) {
        return None;
    }
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == guid)
    {
        return (member.entered
            && !member.dismantled
            && member.participation == Participation::Combat)
            .then_some(member.snapshot);
    }
    let actor = room.bots.actor(guid)?;
    actor.is_alive().then(|| actor.snapshot())
}

fn ordinary_shield(room: &ArenaRoom, target: Target) -> bool {
    match target {
        Target::Member { ticket, hash, .. } => {
            let Some(member) = room.members.get(&ticket) else {
                return false;
            };
            let Some(block) = member.health.get(&hash) else {
                return false;
            };
            if !super::is_shield_block(block.block_type) {
                return false;
            }
            member.shields.get(hash).map_or_else(
                || {
                    crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
                        && member
                            .skills
                            .get(&block.block_guid)
                            .is_none_or(|state| state.shield_sync().enabled)
                },
                |pool| pool.enabled && pool.remaining > 0.0,
            )
        }
        Target::Bot { guid, hash } => room
            .bots
            .health(guid)
            .and_then(|health| health.get(&hash))
            .is_some_and(|block| {
                super::is_shield_block(block.block_type)
                    && room
                        .bots
                        .ordinary_shield_active(guid, hash)
                        .unwrap_or_else(|| {
                            crate::combat_shield::ordinary_shield_capacity(block.block_type)
                                .is_some()
                        })
            }),
        _ => false,
    }
}

fn ultimate_shield(room: &ArenaRoom, target: Target) -> bool {
    let Target::Member { ticket, hash, .. } = target else {
        return false;
    };
    let Some(member) = room.members.get(&ticket) else {
        return false;
    };
    let Some(block) = member.health.get(&hash) else {
        return false;
    };
    super::is_ult_shield_block(block.block_type)
        && member.skills.get(&block.block_guid).is_some_and(|state| {
            let sync = state.shield_sync();
            state.is_ultimate_shield()
                && sync.enabled
                && sync.status.is_some_and(|value| value > 0.0)
        })
}

fn target_allowed(room: &ArenaRoom, owner: u64, target: Target, now: Instant) -> bool {
    match target {
        Target::Member { ticket, guid, .. } => room.members.get(&ticket).is_some_and(|member| {
            !member.protected_until.is_some_and(|until| now < until)
                && hostile(room, owner, guid, false, now)
        }),
        Target::Bot { guid, .. } => {
            !room.bots.is_protected(guid) && hostile(room, owner, guid, true, now)
        }
        _ => false,
    }
}

fn cast_shape(
    flight: &Flight,
    shape: &dyn Shape,
    pose: &Pose,
    distance: f32,
) -> Result<Option<(f32, [f32; 3])>, BalloonError> {
    let origin = flight.position.map(f64::from);
    let direction = flight.direction.map(f64::from);
    let hit = cast_shapes(
        pose,
        Vector::ZERO,
        shape,
        &Pose::translation(origin[0], origin[1], origin[2]),
        Vector::new(direction[0], direction[1], direction[2]),
        &Ball::new(f64::from(flight.radius)),
        ShapeCastOptions {
            max_time_of_impact: f64::from(distance),
            stop_at_penetration: true,
            compute_impact_geometry_on_penetration: true,
            ..ShapeCastOptions::default()
        },
    )
    .map_err(|_| BalloonError::CollisionQuery)?;
    let Some(hit) = hit else {
        return Ok(None);
    };
    if matches!(
        hit.status,
        ShapeCastStatus::Failed | ShapeCastStatus::OutOfIterations
    ) || !hit.time_of_impact.is_finite()
    {
        return Err(BalloonError::CollisionQuery);
    }
    let point = *pose * hit.witness1;
    let point = [point.x as f32, point.y as f32, point.z as f32];
    if !point.iter().all(|value| value.is_finite()) {
        return Err(BalloonError::CollisionQuery);
    }
    Ok(Some((hit.time_of_impact as f32, point)))
}

fn consider(best: &mut Option<Collision>, next: Collision) {
    if !next.distance.is_finite() || next.distance < 0.0 {
        return;
    }
    if best.is_none_or(|old| {
        next.distance < old.distance
            || (next.distance == old.distance && next.target.priority() < old.target.priority())
    }) {
        *best = Some(next);
    }
}

fn sweep(
    room: &ArenaRoom,
    geometry: &ArenaGeometry,
    placements: Option<&PlacedSkills>,
    flight: &Flight,
    step: f32,
) -> Result<Option<Collision>, BalloonError> {
    let scene = geometry
        .sphere_cast_distance(flight.position, flight.direction, step, flight.radius)
        .ok_or(BalloonError::OutsideScene)?;
    let mut best = None;
    if scene < step {
        consider(
            &mut best,
            Collision {
                distance: scene,
                point: std::array::from_fn(|axis| {
                    flight.position[axis] + flight.direction[axis] * scene
                }),
                target: Target::Scene,
            },
        );
    }
    let half = f64::from(BLOCK_SIZE) * 0.5;
    let cell = Cuboid::new(Vector::new(half, half, half));
    for (&ticket, member) in &room.members {
        let guid = member.player.id.get() as u64;
        if guid == flight.owner_guid
            || !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !alive(room, guid)
        {
            continue;
        }
        for (&hash, block) in &member.health {
            if block.hp == 0 {
                continue;
            }
            let Some(pose) = cell_pose(member.snapshot, hash) else {
                continue;
            };
            if let Some((distance, point)) = cast_shape(flight, &cell, &pose, step)? {
                consider(
                    &mut best,
                    Collision {
                        distance,
                        point,
                        target: Target::Member { ticket, guid, hash },
                    },
                );
            }
        }
    }
    for guid in room.bots.guids() {
        let (Some(actor), Some(health)) = (room.bots.actor(guid), room.bots.health(guid)) else {
            continue;
        };
        if guid == flight.owner_guid || !actor.is_alive() || !alive(room, guid) {
            continue;
        }
        for (&hash, block) in health {
            if block.hp == 0 {
                continue;
            }
            let Some(pose) = cell_pose(actor.snapshot(), hash) else {
                continue;
            };
            if let Some((distance, point)) = cast_shape(flight, &cell, &pose, step)? {
                consider(
                    &mut best,
                    Collision {
                        distance,
                        point,
                        target: Target::Bot { guid, hash },
                    },
                );
            }
        }
    }
    let mut buildings = BTreeMap::new();
    if let Some(session) = &room.party_build {
        for block in session.iter() {
            buildings.insert(block.guid, (block.block_type, block.coord, block.rotation));
        }
    }
    if let Some(placements) = placements {
        for item in placements.iter() {
            if let PlacedKind::BuildBlock { block_type } = item.kind {
                buildings.insert(item.guid, (block_type, item.pos, item.rot));
            }
        }
    }
    for (_, (kind, coord, rot)) in buildings {
        let Some((pose, shape)) =
            crate::arena_builder_visibility::builder_shape(room.map_scene_id(), kind, coord, rot)
        else {
            continue;
        };
        if let Some((distance, point)) = cast_shape(flight, shape, &pose, step)? {
            consider(
                &mut best,
                Collision {
                    distance,
                    point,
                    target: Target::Building,
                },
            );
        }
    }
    Ok(best)
}

fn attachment_frame(attachment: &Attachment) -> Vec<u8> {
    let mut out = wire::encode_message_id(380).expect("fixed native message id");
    out.extend(fields::encode_u64(attachment.guid));
    out.extend(fields::encode_u32(attachment.weapon_type));
    out.extend(fields::encode_u32(attachment.skin_type));
    out.extend(fields::encode_u64(attachment.owner_guid));
    out.extend(fields::encode_u64(attachment.target_guid));
    out.extend(fields::encode_u32(SUMMON_ID));
    out.extend(fields::encode_vector3(attachment.local_pos));
    out.extend(fields::encode_rotation([0.0, 0.0, 0.0, 1.0]));
    out
}

impl RoomBalloonBombs {
    /// Called only after the normal Game3041 skill/fuel admission succeeded.
    /// An already-held block keeps its existing deadline.
    pub(crate) fn begin(&mut self, ticket: MemberId, owner_guid: u64, block: u64, now: Instant) {
        self.held.entry((ticket, block)).or_insert(BalloonHold {
            owner_guid,
            next_pulse: now,
            last_issue: None,
        });
    }

    pub(crate) fn stop(&mut self, ticket: MemberId, block: u64) -> bool {
        self.held.remove(&(ticket, block)).is_some()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = (MemberId, u64)> + '_ {
        self.held.keys().copied()
    }

    pub(crate) fn take_due(&mut self, ticket: MemberId, block: u64, now: Instant) -> bool {
        let Some(hold) = self.held.get_mut(&(ticket, block)) else {
            return false;
        };
        if now < hold.next_pulse {
            return false;
        }
        let following = hold.next_pulse + PULSE_INTERVAL;
        hold.next_pulse = if following > now {
            following
        } else {
            now + PULSE_INTERVAL
        };
        true
    }

    pub(crate) fn new_issue(
        &mut self,
        ticket: MemberId,
        block: u64,
        issue: Option<BalloonError>,
    ) -> Option<BalloonError> {
        let hold = self.held.get_mut(&(ticket, block))?;
        if std::mem::replace(&mut hold.last_issue, issue) == issue {
            None
        } else {
            issue
        }
    }

    pub(crate) fn discard_flight(&mut self, projectile: u64) {
        self.flights.remove(&projectile);
    }

    /// Accept a pulse only after the existing skill/fuel path admitted it.
    pub(crate) fn launch(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        block_guid: u64,
        projectile_guid: u64,
        now: Instant,
    ) -> Result<BalloonLaunch, BalloonError> {
        if projectile_guid == 0 || self.flights.contains_key(&projectile_guid) {
            return Err(BalloonError::DuplicateProjectile);
        }
        let member = room
            .members
            .get(&ticket)
            .ok_or(BalloonError::InvalidEmitter)?;
        let owner_guid = member.player.id.get() as u64;
        if !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !alive(room, owner_guid)
            || room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
            || room.emp_silence.is_silenced(owner_guid, block_guid, now)
            || room.has_spec_perm_at(owner_guid, crate::combat_status::COMBAT_SPEC_INVISIBLE, now)
            || !member
                .skills
                .get(&block_guid)
                .is_some_and(|state| state.is_consuming_fuel())
        {
            return Err(BalloonError::InvalidEmitter);
        }
        let block = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == block_guid && block.block_type == 3511010)
            .ok_or(BalloonError::InvalidEmitter)?;
        let grid = <[i16; 3]>::try_from(block.position.as_slice())
            .map_err(|_| BalloonError::InvalidEmitter)?;
        let hash = grid_position_key(grid);
        if !member
            .health
            .get(&hash)
            .is_some_and(|health| health.block_guid == block_guid && health.hp > 0)
        {
            return Err(BalloonError::InvalidEmitter);
        }
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let weapon = catalog
            .weapon(garage, block, EquipmentControl::Player)
            .ok_or(BalloonError::InvalidConfig)?;
        if weapon.config.component() != Some("skill_gravity_bomb")
            || !matches!(weapon.weapon_type_id, 3511010 | 3511011)
            || (matches!(garage, 14 | 15) && weapon.weapon_type_id != 3511011)
        {
            return Err(BalloonError::InvalidConfig);
        }
        let (action_name, action) = match weapon.weapon_type_id {
            3511010 => ("emit_3511010", catalog.actions.get("emit_3511010")),
            _ => ("emit_3511011", catalog.actions.get("emit_3511011")),
        };
        let action = action.ok_or(BalloonError::InvalidConfig)?;
        if action.get("template").and_then(|v| v.as_str()) != Some("emit")
            || action.get("client_perform").and_then(|v| v.as_u64()) != Some(1)
            || action
                .get("geom")
                .and_then(|v| v.get("type"))
                .and_then(|v| v.as_u64())
                != Some(0)
        {
            return Err(BalloonError::InvalidConfig);
        }
        let number = |name: &str| {
            action
                .get(name)
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| v.is_finite() && *v > 0.0)
        };
        let range = number("max_distance").ok_or(BalloonError::InvalidConfig)?;
        let emit_force = number("force").ok_or(BalloonError::InvalidConfig)?;
        let life =
            Duration::try_from_secs_f32(number("lasting_time").ok_or(BalloonError::InvalidConfig)?)
                .map_err(|_| BalloonError::InvalidConfig)?;
        let radius = action
            .get("geom")
            .and_then(|v| v.get("size"))
            .and_then(|v| v.get(0))
            .and_then(|v| v.as_f64())
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or(BalloonError::InvalidConfig)?;
        let speed = weapon
            .config
            .muzzle_velocity
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or(BalloonError::InvalidConfig)?;
        if weapon.config.fuel().is_none() {
            return Err(BalloonError::InvalidConfig);
        }
        let barrel = member
            .barrels
            .get(&block_guid)
            .ok_or(BalloonError::InvalidEmitter)?;
        if !matches!(barrel.selected, -1 | 0)
            || !barrel
                .positions
                .first()
                .is_some_and(|pos| pos.iter().all(|v| v.is_finite()))
        {
            return Err(BalloonError::InvalidEmitter);
        }
        let raw = *barrel
            .directions
            .first()
            .ok_or(BalloonError::InvalidEmitter)?;
        let norm = raw
            .iter()
            .map(|v| f64::from(*v).powi(2))
            .sum::<f64>()
            .sqrt();
        if !norm.is_finite() || norm <= f64::EPSILON || cell_pose(member.snapshot, hash).is_none() {
            return Err(BalloonError::InvalidEmitter);
        }
        let origin = block_world_position(member.snapshot, hash);
        let direction = raw.map(|v| (f64::from(v) / norm) as f32);
        let skin_type = crate::arena_skills::block_skin_type(&member.plan, block_guid);
        let expires_at = now.checked_add(life).ok_or(BalloonError::InvalidConfig)?;
        self.flights.insert(
            projectile_guid,
            Flight {
                owner_guid,
                block_guid,
                weapon_type: weapon.weapon_type_id,
                skin_type,
                position: origin,
                direction,
                speed,
                radius,
                range,
                travelled: 0.0,
                last_tick: now,
                expires_at,
            },
        );
        Ok(BalloonLaunch {
            projectile_guid,
            owner_guid,
            block_guid,
            block_hash: hash,
            weapon_type: weapon.weapon_type_id,
            skin_type,
            action_name,
            origin,
            direction,
            speed,
            emit_force,
            radius,
            range,
            lifetime: life,
        })
    }

    /// Call once per room tick. Insert `created.placed` before broadcasting
    /// its Game380, and remove `removed.guid` from the shared placement ledger.
    pub(crate) fn tick(
        &mut self,
        room: &ArenaRoom,
        geometry: &ArenaGeometry,
        placements: Option<&PlacedSkills>,
        now: Instant,
        bot_physics_step: bool,
    ) -> BalloonOutput {
        let mut output = BalloonOutput::default();
        let stale: Vec<_> = self
            .attachments
            .iter()
            .filter_map(|(&guid, item)| {
                let missing_ledger = placements.is_none_or(|placed| placed.get(guid).is_none());
                (now >= item.expires_at
                    || target_snapshot(room, item.target_guid).is_none()
                    || missing_ledger)
                    .then_some((guid, missing_ledger))
            })
            .collect();
        for (guid, missing_ledger) in stale {
            self.attachments.remove(&guid);
            // A shared hit already removed this summon and emitted its 397.
            if !missing_ledger {
                output.removed.push(BalloonRemoved {
                    guid,
                    frame: ArenaFrame {
                        to: None,
                        body: arena_messages::delete_summon(guid, false),
                    },
                });
            }
        }
        let flights = std::mem::take(&mut self.flights);
        for (id, mut flight) in flights {
            let Some(elapsed) = now.checked_duration_since(flight.last_tick) else {
                output.issues.push((id, BalloonError::NonMonotonicTime));
                self.flights.insert(id, flight);
                continue;
            };
            let allowed = elapsed.min(
                flight
                    .expires_at
                    .saturating_duration_since(flight.last_tick),
            );
            let remaining = (flight.range - flight.travelled).max(0.0);
            let requested =
                (allowed.as_secs_f64() * f64::from(flight.speed)).min(f64::from(remaining)) as f32;
            if requested <= 0.0 {
                if now >= flight.expires_at || remaining <= 0.0 {
                    output.finished.push(id);
                } else {
                    self.flights.insert(id, flight);
                }
                continue;
            }
            let Some((step, exits)) = known_step(
                geometry.known_bounds(),
                flight.position,
                flight.direction,
                requested,
            ) else {
                output.issues.push((id, BalloonError::OutsideScene));
                output.finished.push(id);
                continue;
            };
            if step <= 0.0 {
                output.issues.push((id, BalloonError::OutsideScene));
                output.finished.push(id);
                continue;
            }
            let impact = match sweep(room, geometry, placements, &flight, step) {
                Ok(hit) => hit,
                Err(issue) => {
                    output.issues.push((id, issue));
                    output.finished.push(id);
                    continue;
                }
            };
            let distance = impact.map_or(step, |hit| hit.distance);
            let previous = flight.last_tick;
            flight.position = std::array::from_fn(|axis| {
                flight.position[axis] + flight.direction[axis] * distance
            });
            flight.travelled += distance;
            flight.last_tick = now;
            if let Some(hit) = impact {
                output.finished.push(id);
                if !target_allowed(room, flight.owner_guid, hit.target, now)
                    || ultimate_shield(room, hit.target)
                {
                    continue;
                }
                let (target_guid, block_hash) = match hit.target {
                    Target::Member { guid, hash, .. } | Target::Bot { guid, hash } => (guid, hash),
                    _ => continue,
                };
                if ordinary_shield(room, hit.target) {
                    output.shield_hits.push(BalloonShieldHit {
                        attacker: flight.owner_guid,
                        weapon_type: flight.weapon_type,
                        target: target_guid,
                        block_hash,
                        position: hit.point,
                        damage: 1,
                    });
                }
                if self
                    .attachments
                    .values()
                    .filter(|item| item.target_guid == target_guid)
                    .count()
                    >= MAX_PER_TARGET
                {
                    continue;
                }
                let Some(snapshot) = target_snapshot(room, target_guid) else {
                    continue;
                };
                let Some(local_pos) = local_point(snapshot, hit.point) else {
                    continue;
                };
                let impact_at = previous
                    .checked_add(Duration::from_secs_f64(
                        f64::from(distance) / f64::from(flight.speed),
                    ))
                    .unwrap_or(now);
                let Some(expires_at) = impact_at.checked_add(ATTACH_LIFETIME) else {
                    continue;
                };
                if expires_at <= now {
                    continue;
                }
                let guid = crate::arena_skills::next_placed_guid();
                let attachment = Attachment {
                    guid,
                    owner_guid: flight.owner_guid,
                    target_guid,
                    weapon_type: flight.weapon_type,
                    skin_type: flight.skin_type,
                    local_pos,
                    expires_at,
                };
                let body = attachment_frame(&attachment);
                let placed = PlacedItem {
                    guid,
                    owner: flight.owner_guid,
                    block_guid: flight.block_guid,
                    kind: PlacedKind::Summon {
                        summon_id: SUMMON_ID,
                    },
                    pos: hit.point,
                    rot: [0.0, 0.0, 0.0, 1.0],
                    hp: SUMMON_HP,
                    max_hp: SUMMON_HP,
                    block_hash: None,
                    created: impact_at,
                };
                self.attachments.insert(guid, attachment);
                output.created.push(BalloonCreated {
                    frame: ArenaFrame { to: None, body },
                    placed,
                    target_guid,
                });
            } else if exits {
                output.issues.push((id, BalloonError::OutsideScene));
                output.finished.push(id);
            } else if flight.travelled >= flight.range || now >= flight.expires_at {
                output.finished.push(id);
            } else {
                self.flights.insert(id, flight);
            }
        }
        if bot_physics_step {
            let mut forces = BTreeMap::<u64, f32>::new();
            for attachment in self.attachments.values() {
                let guid = attachment.target_guid;
                if !room.bots.can_receive_magnet_force(guid) {
                    continue;
                }
                let Some(actor) = room.bots.actor(guid) else {
                    continue;
                };
                let vertical_speed = actor.snapshot().velocity[1].abs().floor();
                if !vertical_speed.is_finite() {
                    continue;
                }
                // `speed_to_km_speed` multiplies by 0.36. This is the
                // recovered linear force_weak curve for summon 2, count 1.
                let weakness = (vertical_speed * 0.36 / 30.0).clamp(0.0, 1.0);
                *forces.entry(guid).or_default() += (2500.0 + 2500.0) * (1.0 - weakness);
            }
            output.robot_forces = forces
                .into_iter()
                .filter_map(|(guid, force)| {
                    (force > 0.0).then_some(BalloonBotForce {
                        guid,
                        world_force: [0.0, force, 0.0],
                    })
                })
                .collect();
        }
        output
    }

    /// Reply to native Game1042 after its GUID is checked against this room.
    pub(crate) fn size_reply(
        &self,
        room: &ArenaRoom,
        placements: &PlacedSkills,
        guid: u64,
        now: Instant,
    ) -> Option<Vec<u8>> {
        let item = self.attachments.get(&guid)?;
        if now >= item.expires_at || !placements.get(guid).is_some_and(|placed| placed.hp > 0.0) {
            return None;
        }
        let position = world_point(target_snapshot(room, item.target_guid)?, item.local_pos)?;
        let mut out = wire::encode_message_id(395).expect("fixed native message id");
        out.extend(fields::encode_u64(guid));
        out.extend(fields::encode_u32(1));
        out.extend(fields::encode_vector3(position));
        Some(out)
    }

    /// Forget an attachment already removed by the shared summon damage path.
    pub(crate) fn forget(&mut self, guid: u64) {
        self.attachments.remove(&guid);
    }

    /// Replaying requires the target vehicles to have been created first.
    pub(crate) fn active_frames(
        &self,
        room: &ArenaRoom,
        placements: &PlacedSkills,
        now: Instant,
    ) -> Vec<Vec<u8>> {
        self.attachments
            .values()
            .filter_map(|item| {
                let size = self.size_reply(room, placements, item.guid, now)?;
                Some([attachment_frame(item), size])
            })
            .flatten()
            .collect()
    }

    /// Close every projectile and attachment owned by a departing member.
    pub(crate) fn remove_owner(&mut self, owner: u64) -> BalloonOutput {
        let mut output = BalloonOutput::default();
        self.held.retain(|_, hold| hold.owner_guid != owner);
        let flights: Vec<_> = self
            .flights
            .iter()
            .filter_map(|(&id, flight)| (flight.owner_guid == owner).then_some(id))
            .collect();
        for id in flights {
            self.flights.remove(&id);
            output.finished.push(id);
        }
        let summons: Vec<_> = self
            .attachments
            .iter()
            .filter_map(|(&id, item)| (item.owner_guid == owner).then_some(id))
            .collect();
        for guid in summons {
            self.attachments.remove(&guid);
            output.removed.push(BalloonRemoved {
                guid,
                frame: ArenaFrame {
                    to: None,
                    body: arena_messages::delete_summon(guid, false),
                },
            });
        }
        output
    }

    /// Close all remaining state when the room ends.
    pub(crate) fn clear_all(&mut self) -> BalloonOutput {
        let mut output = BalloonOutput::default();
        self.held.clear();
        output
            .finished
            .extend(std::mem::take(&mut self.flights).into_keys());
        output.removed.extend(
            std::mem::take(&mut self.attachments)
                .into_keys()
                .map(|guid| BalloonRemoved {
                    guid,
                    frame: ArenaFrame {
                        to: None,
                        body: arena_messages::delete_summon(guid, false),
                    },
                }),
        );
        output
    }
}


