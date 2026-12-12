//! Room scheduling and authenticated client routing for remote bomb 3111030.
//!
//! The 1041 candidate is identified by the recovered same-numbered tank row,
//! its 200 HP, four-wheel configuration and self-bomb skill. Its link to
//! `robotctrl_3111030` is a private-server choice, not an observed action.
//! The 2023 player-video transcription lists module 2500 and core 450 for a
//! 200 HP bomb car. Those values are used here as private compatibility rules;
//! their association with the candidate has not been confirmed by the native
//! service. A 20-scene-unit blast, direct line of sight and blocking the whole
//! target while any shield is active are private, conservative choices.
//!
//! Game540 and Game1000 create the client model only. The shared combat paths
//! must explicitly include this module's collision proxies and pass verified
//! hits back to its own HP ledger. The controlled car is not an AI actor.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use super::{
    ClearFrame, GameSession, IdentityCore, IdentityError, encoded_response,
    identity_gravity_gun::session_can_control, identity_magnet, modes, unix_millis,
};
use crate::arena::combat::{self, CombatCatalog};
use crate::arena::volley::{self, munition_tanks};
use crate::arena::{ArenaMember, ArenaRoom, HitOutcome, MemberId, Participation, RoomId};
use crate::arena_infinite::{ArenaFrame, ArenaPhase, DamageSource};
use crate::arena_remote_bomb::{
    ControlEndReason, ControlledBomb, FlightEndKind, RemoteBombError, RemoteBombFlight,
    RoomRemoteBombs,
};
use crate::arena_skills::{PlacedKind, PlacedSkills};
use crate::client_gameplay::{self, Action};
use crate::munitions::SceneSweep;
use crate::munitions_scene::{MunitionScene, TankColliders};
use crate::{arena_messages, arena_skills};

const PRIVATE_BLAST_RADIUS: f32 = 20.0;
const PRIVATE_MODULE_DAMAGE: u16 = 2500;
const PRIVATE_CORE_DAMAGE: u16 = 450;
const SOURCE_WEAPON: u32 = 3_111_030;

struct FlightSlot {
    flight: RemoteBombFlight,
    frame_cnt: u32,
    last_sent_frame: u32,
}

struct RemoteRoom {
    scene_id: u64,
    flights: Vec<FlightSlot>,
    controls: RoomRemoteBombs,
    /// A single input focus per owner, including its in-flight interval.
    sources: BTreeMap<u64, u64>,
}

impl RemoteRoom {
    fn empty(&self) -> bool {
        self.flights.is_empty() && self.controls.is_empty()
    }
}

#[derive(Default)]
pub(super) struct RemoteBombSchedule {
    rooms: BTreeMap<RoomId, RemoteRoom>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RemoteBombEvent {
    FlightEnded {
        owner: u64,
        projectile: u64,
        kind: FlightEndKind,
    },
    ControlEnded {
        owner: u64,
        robot: u64,
        position: [f32; 3],
        reason: RemoteControlEnd,
        hits: usize,
        blast_issue: Option<BlastIssue>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteControlEnd {
    Detonated,
    Expired,
    OwnerLeft,
    OwnerUnavailable,
    Destroyed,
    RoundEnded,
}

impl From<ControlEndReason> for RemoteControlEnd {
    fn from(reason: ControlEndReason) -> Self {
        match reason {
            ControlEndReason::Detonated => Self::Detonated,
            ControlEndReason::Expired => Self::Expired,
            ControlEndReason::OwnerLeft => Self::OwnerLeft,
            ControlEndReason::Destroyed => Self::Destroyed,
            ControlEndReason::RoundEnded => Self::RoundEnded,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlastIssue {
    SceneMeshUnavailable,
    UnknownBuilderGeometry,
}

pub(super) struct RemoteBombDispatch {
    /// Frames returned on the current connection. Observer delivery is done.
    pub frames: Vec<ClearFrame>,
    pub events: Vec<RemoteBombEvent>,
}

pub(super) struct RemoteBombCleanup {
    /// The caller can append these to the existing room-leave cleanup batch.
    pub frames: Vec<Vec<u8>>,
    pub events: Vec<RemoteBombEvent>,
}

/// A live core, identified by the same grid hash used by other tank hits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RemoteBombBlock {
    pub owner: u64,
    pub robot: u64,
    pub block_guid: u64,
    pub block_hash: u32,
    pub center: [f32; 3],
    pub hp: u16,
}

pub(super) struct RemoteBombHit {
    pub robot: u64,
    pub block_hash: u32,
    pub before_hp: u16,
    pub after_hp: u16,
    /// Broadcast these frames in order to all entered members, including the
    /// controller and the shooter.
    pub frames: Vec<Vec<u8>>,
    pub events: Vec<RemoteBombEvent>,
}

fn control_event(end: &crate::arena_remote_bomb::ControlEnd) -> RemoteBombEvent {
    RemoteBombEvent::ControlEnded {
        owner: end.bomb.owner,
        robot: end.bomb.robot_guid,
        position: end.bomb.pose.pos,
        reason: end.reason.into(),
        hits: 0,
        blast_issue: None,
    }
}

impl RemoteBombSchedule {
    pub(crate) fn discard_room(&mut self, room_id: RoomId) {
        self.rooms.remove(&room_id);
    }

    pub(super) fn busy(&self, room: RoomId, owner: u64) -> bool {
        self.rooms
            .get(&room)
            .is_some_and(|entry| entry.sources.contains_key(&owner))
    }

    /// Current 1041 boxes for the existing authoritative munition scene.
    /// The caller shares this snapshot with the other colliders for a tick.
    pub(super) fn collision_proxies(
        &self,
        room_id: RoomId,
        room: &ArenaRoom,
        mode: Option<&modes::ModeMatch>,
        now: Instant,
    ) -> Vec<TankColliders> {
        let Some(state) = self.rooms.get(&room_id) else {
            return Vec::new();
        };
        state
            .controls
            .active(room.scene_id(), now)
            .filter(|bomb| live_bomb_in_room(state, room, mode, bomb))
            .filter_map(|bomb| {
                let (&hash, _) = bomb.health.iter().find(|(_, block)| {
                    block.block_guid == bomb.robot_block && block.block_type == 1041 && block.hp > 0
                })?;
                let grid = combat::decode_grid_position_key(hash);
                let center = grid.map(|axis| f32::from(axis) * volley::BLOCK_SIZE);
                let team = room
                    .combat_teams
                    .get(&bomb.owner)
                    .copied()
                    .map(u32::from)
                    .unwrap_or(u32::MAX - bomb.owner as u32);
                Some(TankColliders::from_local(
                    bomb.robot_guid,
                    team,
                    bomb.pose.pos,
                    bomb.pose.rotation,
                    &[(u64::from(hash), center, [volley::BLOCK_SIZE * 0.5; 3])],
                ))
            })
            .collect()
    }

    /// Resolve only a living, in-scene core; no client-reported position is
    /// trusted. This is suitable for the ordinary hit preflight.
    pub(super) fn target_block(
        &self,
        room_id: RoomId,
        room: &ArenaRoom,
        mode: Option<&modes::ModeMatch>,
        robot: u64,
        block_hash: u32,
        now: Instant,
    ) -> Option<RemoteBombBlock> {
        let state = self.rooms.get(&room_id)?;
        let bomb = state
            .controls
            .active(room.scene_id(), now)
            .find(|bomb| bomb.robot_guid == robot)?;
        if !live_bomb_in_room(state, room, mode, bomb) {
            return None;
        }
        let block = bomb.health.get(&block_hash)?;
        if block.block_guid != bomb.robot_block || block.block_type != 1041 || block.hp == 0 {
            return None;
        }
        Some(RemoteBombBlock {
            owner: bomb.owner,
            robot,
            block_guid: block.block_guid,
            block_hash,
            center: volley::block_world_position(bomb.pose, block_hash),
            hp: block.hp,
        })
    }

    /// Settle a collision emitted by the existing authoritative room engine.
    /// The caller must retain its normal shot replay check and invoke this
    /// only for the target actually returned by that engine.
    pub(super) fn settle_shell_hit(
        &mut self,
        room_id: RoomId,
        room: &ArenaRoom,
        mode: Option<&modes::ModeMatch>,
        shell: &volley::BotShellHit,
        target: (u64, u32),
        catalog: &CombatCatalog,
        now: Instant,
    ) -> Option<RemoteBombHit> {
        let block = self.target_block(room_id, room, mode, target.0, target.1, now)?;
        if !hostile_to_owner(room, shell.intent.tank_guid, block.owner) {
            return None;
        }
        let damage = if shell.area {
            // The room already attenuated this shell at the actual impact.
            // Routing through the unattenuated core column again would undo it.
            shell.damage
        } else {
            let base_damage = catalog
                .weapon_damage(shell.weapon_type)
                .map_or(shell.damage, |profile| profile.damage_vs_core);
            let numbered = format!("damage_{}_0", shell.weapon_type);
            let emitted = format!("emit_{}", shell.weapon_type);
            let action = catalog
                .emitter_hit_action_id(&emitted, shell.weapon_type)
                .filter(|name| catalog.actions.contains_key(name))
                .or_else(|| {
                    catalog
                        .actions
                        .get_key_value(&numbered)
                        .map(|(key, _)| key.clone())
                })
                .or_else(|| {
                    catalog
                        .damage_action_id(shell.weapon_type)
                        .map(str::to_owned)
                })
                .unwrap_or(numbered);
            match crate::combat_damage::route_damage_for_action(
                1041,
                action.as_bytes(),
                base_damage,
                catalog,
            ) {
                crate::combat_damage::DamageRoute::Hull { damage, .. } => damage,
                _ => return None,
            }
        };
        self.apply_core_hit(room_id, room.scene_id(), block, damage, now)
    }

    /// The normal Game3020 or Game3049 handler must first validate its shot,
    /// range, scene visibility, first block, cadence and applicable replay key.
    /// Damage is resolved again from the authenticated player's live equipped
    /// block and the server catalog, never from a client-supplied amount.
    pub(super) fn settle_validated_player_hit(
        &mut self,
        room_id: RoomId,
        room: &ArenaRoom,
        mode: Option<&modes::ModeMatch>,
        game: &GameSession,
        weapon_block: u64,
        target: (u64, u32),
        catalog: &CombatCatalog,
        now: Instant,
    ) -> Option<RemoteBombHit> {
        if !session_can_control(Some(game), room_id) {
            return None;
        }
        let attacker = game.player.get() as u64;
        let member = room.members.get(&game.ticket)?;
        if member.player.id != game.player
            || !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
        {
            return None;
        }
        let equipped = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == weapon_block)?;
        if !member
            .health
            .values()
            .any(|block| block.block_guid == equipped.id && block.hp > 0)
        {
            return None;
        }
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let weapon = catalog.weapon(garage, equipped, combat::EquipmentControl::Player)?;
        let base_damage = if super::is_hand_gun_skill(&weapon.config) {
            weapon
                .config
                .damage
                .or_else(|| super::hand_gun_damage(equipped.block_type))?
        } else {
            combat::reported_shot_damage(equipped.block_type, weapon.config.damage)?
        };
        let action = catalog
            .damage_action_id(weapon.weapon_type_id)
            .or_else(|| catalog.damage_action_id(equipped.block_type))
            .unwrap_or("damage_4020");
        let damage = match crate::combat_damage::route_damage_for_action(
            1041,
            action.as_bytes(),
            base_damage,
            catalog,
        ) {
            crate::combat_damage::DamageRoute::Hull { damage, .. } => damage,
            _ => return None,
        };
        let block = self.target_block(room_id, room, mode, target.0, target.1, now)?;
        if !hostile_to_owner(room, attacker, block.owner) {
            return None;
        }
        self.apply_core_hit(room_id, room.scene_id(), block, damage, now)
    }

    fn apply_core_hit(
        &mut self,
        room_id: RoomId,
        scene: u64,
        block: RemoteBombBlock,
        damage: u16,
        now: Instant,
    ) -> Option<RemoteBombHit> {
        let (hit, empty) = {
            let state = self
                .rooms
                .get_mut(&room_id)
                .filter(|state| state.scene_id == scene)?;
            let hit =
                state
                    .controls
                    .damage_core(scene, block.robot, block.block_hash, damage, now)?;
            if hit.end.is_some() {
                state.sources.remove(&block.owner);
            }
            (hit, state.empty())
        };
        if empty {
            self.rooms.remove(&room_id);
        }
        let mut frames = vec![
            arena_messages::combat_hp(hit.robot, hit.block_hash, hit.after_hp),
            arena_messages::combat_hp_status(
                hit.robot,
                hit.block_hash,
                combat::hp_status(hit.after_hp, hit.max_hp),
            ),
        ];
        let mut events = Vec::new();
        if let Some(end) = hit.end {
            frames.push(end.removal_frame());
            events.push(control_event(&end));
        }
        Some(RemoteBombHit {
            robot: hit.robot,
            block_hash: hit.block_hash,
            before_hp: hit.before_hp,
            after_hp: hit.after_hp,
            frames,
            events,
        })
    }

    /// Call only after the normal cooldown accepted the launch. The owner and
    /// source block come from the admitted flight, not from a second request.
    pub(super) fn register(
        &mut self,
        room: RoomId,
        scene_id: u64,
        flight: RemoteBombFlight,
    ) -> Result<(), RemoteBombError> {
        let owner = flight.owner();
        let source = flight.source_block();
        let frame_cnt = flight.frame_cnt();
        let state = self.rooms.entry(room).or_insert_with(|| RemoteRoom {
            scene_id,
            flights: Vec::new(),
            controls: RoomRemoteBombs::default(),
            sources: BTreeMap::new(),
        });
        if state.scene_id != scene_id {
            return Err(RemoteBombError::WrongScene);
        }
        if state.sources.contains_key(&owner) {
            return Err(RemoteBombError::OwnerAlreadyControlling);
        }
        state.sources.insert(owner, source);
        state.flights.push(FlightSlot {
            flight,
            frame_cnt,
            last_sent_frame: frame_cnt,
        });
        Ok(())
    }

    /// Remove a departure/dismantle without detonating. Scene matching keeps
    /// an old room cleanup from removing a newer session's robot.
    pub(super) fn remove_owner(
        &mut self,
        room: RoomId,
        scene_id: u64,
        owner: u64,
    ) -> RemoteBombCleanup {
        let mut output = RemoteBombCleanup {
            frames: Vec::new(),
            events: Vec::new(),
        };
        let Some(state) = self
            .rooms
            .get_mut(&room)
            .filter(|state| state.scene_id == scene_id)
        else {
            return output;
        };
        state.sources.remove(&owner);
        let mut retained = Vec::new();
        for mut slot in std::mem::take(&mut state.flights) {
            if slot.flight.owner() == owner {
                if let Some(end) = slot.flight.cancel() {
                    output.frames.push(end.removal_frame());
                    output.events.push(RemoteBombEvent::FlightEnded {
                        owner,
                        projectile: end.projectile_guid,
                        kind: end.kind,
                    });
                }
            } else {
                retained.push(slot);
            }
        }
        state.flights = retained;
        if let Some(end) = state.controls.remove_owner(scene_id, owner) {
            output.frames.push(end.removal_frame());
            output.events.push(control_event(&end));
        }
        if state.empty() {
            self.rooms.remove(&room);
        }
        output
    }

    /// For a future registered HP path, remove the matching controlled car
    /// when its real health reaches zero. Destruction never detonates it.
    pub(super) fn remove_robot(
        &mut self,
        room: RoomId,
        scene_id: u64,
        robot: u64,
    ) -> RemoteBombCleanup {
        let mut output = RemoteBombCleanup {
            frames: Vec::new(),
            events: Vec::new(),
        };
        let Some(state) = self
            .rooms
            .get_mut(&room)
            .filter(|state| state.scene_id == scene_id)
        else {
            return output;
        };
        if let Some(end) = state.controls.remove_robot(scene_id, robot) {
            state.sources.remove(&end.bomb.owner);
            output.frames.push(end.removal_frame());
            output.events.push(control_event(&end));
        }
        if state.empty() {
            self.rooms.remove(&room);
        }
        output
    }

    fn expire_room(&mut self, room: RoomId, now: Instant) -> RemoteBombCleanup {
        let mut output = RemoteBombCleanup {
            frames: Vec::new(),
            events: Vec::new(),
        };
        let Some(state) = self.rooms.get_mut(&room) else {
            return output;
        };
        for end in state.controls.expire(now) {
            state.sources.remove(&end.bomb.owner);
            output.frames.push(end.removal_frame());
            output.events.push(control_event(&end));
        }
        if state.empty() {
            self.rooms.remove(&room);
        }
        output
    }

    fn invalidate_owner(&mut self, room: RoomId, scene: u64, owner: u64) -> RemoteBombCleanup {
        let mut cleanup = self.remove_owner(room, scene, owner);
        for event in &mut cleanup.events {
            if let RemoteBombEvent::ControlEnded { reason, .. } = event {
                *reason = RemoteControlEnd::OwnerUnavailable;
            }
        }
        cleanup
    }
}

fn live_bomb_in_room(
    state: &RemoteRoom,
    room: &ArenaRoom,
    mode: Option<&modes::ModeMatch>,
    bomb: &ControlledBomb,
) -> bool {
    if state.scene_id != room.scene_id()
        || !room.accepting_entrants
        || room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Ended)
        || mode.is_some_and(|mode| mode.is_preparing_capture() || mode.is_ended())
    {
        return false;
    }
    room.members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == bomb.owner)
        .is_some_and(|(ticket, _)| {
            owner_present(room, mode, *ticket, bomb.owner, bomb.source_block)
        })
}

fn hostile_to_owner(room: &ArenaRoom, attacker: u64, owner: u64) -> bool {
    combat::hitscan::targetable_enemy(room, attacker, owner)
        && (!room.is_creative()
            || room
                .creative_duels
                .contains(&(attacker.min(owner), attacker.max(owner))))
}

fn owner_present(
    room: &ArenaRoom,
    mode: Option<&modes::ModeMatch>,
    ticket: MemberId,
    owner: u64,
    source: u64,
) -> bool {
    let Some(member) = room.members.get(&ticket) else {
        return false;
    };
    member.player.id.get() as u64 == owner
        && member.entered
        && !member.dismantled
        && member.participation == Participation::Combat
        && room.combat_alive.get(&owner) != Some(&false)
        && room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(owner))
            .is_none_or(|competitor| competitor.alive)
        && mode
            .and_then(|mode| mode.participant_alive(owner))
            .unwrap_or(true)
        && member
            .plan
            .plan
            .iter()
            .any(|block| block.id == source && block.block_type == SOURCE_WEAPON)
        && member.health.values().any(|health| {
            health.block_guid == source && health.block_type == SOURCE_WEAPON && health.hp > 0
        })
}

fn member_has_active_shield(member: &ArenaMember) -> bool {
    member.health.iter().any(|(&hash, block)| {
        if block.hp == 0 {
            return false;
        }
        if combat::is_ult_shield_block(block.block_type) {
            return member.skills.get(&block.block_guid).is_some_and(|state| {
                let shield = state.shield_sync();
                state.is_ultimate_shield()
                    && shield.enabled
                    && shield.status.is_some_and(|value| value > 0.0)
            });
        }
        combat::is_shield_block(block.block_type)
            && member.shields.get(hash).map_or_else(
                || {
                    crate::combat_shield::ordinary_shield_capacity(block.block_type).is_some()
                        && member
                            .skills
                            .get(&block.block_guid)
                            .is_none_or(|state| state.shield_sync().enabled)
                },
                |pool| pool.enabled && pool.remaining > 0.0,
            )
    })
}

fn has_active_shield(room: &ArenaRoom, target: u64) -> bool {
    if let Some(member) = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == target)
    {
        return member_has_active_shield(member);
    }
    room.bots.health(target).is_some_and(|health| {
        health.iter().any(|(&hash, block)| {
            if block.hp == 0 {
                return false;
            }
            // The current bot runtime has no ultimate shield energy ledger.
            // Treat its surviving switch as blocking rather than bypass it.
            combat::is_ult_shield_block(block.block_type)
                || (combat::is_shield_block(block.block_type)
                    && room
                        .bots
                        .ordinary_shield_active(target, hash)
                        .unwrap_or_else(|| {
                            crate::combat_shield::ordinary_shield_capacity(block.block_type)
                                .is_some()
                        }))
        })
    })
}

fn ray_start(from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    let delta: [f32; 3] = std::array::from_fn(|axis| to[axis] - from[axis]);
    let distance = delta.iter().map(|axis| axis * axis).sum::<f32>().sqrt();
    // Move an infinitesimal distance along the ray so a bomb resting on the
    // floor does not regard its own supporting surface as an obstruction.
    if distance.is_finite() && distance > 1e-3 {
        std::array::from_fn(|axis| from[axis] + delta[axis] * (1e-3 / distance))
    } else {
        from
    }
}

/// Reuse the room's target and HP settlement paths. One active shield blocks
/// the whole target because no 1041 shield damage or shield blast shape is
/// recovered. Unknown builder shapes prevent a claimed clear line of sight.
fn blast_hits(
    room: &mut ArenaRoom,
    mode: Option<&modes::ModeMatch>,
    placements: Option<&PlacedSkills>,
    geometry: &crate::arena_geometry::ArenaGeometry,
    catalog: &CombatCatalog,
    owner: u64,
    origin: [f32; 3],
    now: Instant,
) -> (Vec<HitOutcome>, Option<BlastIssue>) {
    identity_magnet::refresh_fixed_combat_teams(room, mode);
    let mut builders: Vec<(u8, [f32; 3], [f32; 4])> = room
        .party_build
        .iter()
        .flat_map(|session| session.iter())
        .map(|block| (block.block_type, block.coord, block.rotation))
        .collect();
    builders.extend(
        placements
            .into_iter()
            .flat_map(|items| items.iter())
            .filter_map(|item| match item.kind {
                PlacedKind::BuildBlock { block_type } => Some((block_type, item.pos, item.rot)),
                _ => None,
            }),
    );
    if builders.iter().any(|&(kind, coord, rotation)| {
        crate::arena_builder_visibility::builder_shape(room.map_scene_id(), kind, coord, rotation)
            .is_none()
    }) {
        return (Vec::new(), Some(BlastIssue::UnknownBuilderGeometry));
    }
    let Some(mesh) = room.munitions.ensure_mesh(geometry) else {
        return (Vec::new(), Some(BlastIssue::SceneMeshUnavailable));
    };
    let mut scene = MunitionScene::from_shared(mesh);
    scene.set_tanks(munition_tanks(room));
    // The operator is not an explosion target and cannot mask all rays when
    // the freshly spawned bomb is still inside the owner's hull.
    scene.ignore_player(Some(owner));
    let candidates = volley::grenade_targets(room, owner, origin, PRIVATE_BLAST_RADIUS, None);
    let break_core = !room
        .infinite
        .as_ref()
        .is_some_and(|rules| rules.phase() == ArenaPhase::Running);
    let mut hits = Vec::new();
    for hit in candidates {
        let target = hit.target;
        let Some((ticket, block_type, protected, robot)) = room
            .members
            .iter()
            .find_map(|(ticket, member)| {
                (member.player.id.get() as u64 == target)
                    .then(|| {
                        member.health.get(&hit.block_hash).map(|block| {
                            (
                                Some(*ticket),
                                block.block_type,
                                member.protected_until.is_some_and(|until| now < until),
                                false,
                            )
                        })
                    })
                    .flatten()
            })
            .or_else(|| {
                let actor = room.bots.actor(target)?;
                let block = room.bots.health(target)?.get(&hit.block_hash)?;
                actor.is_alive().then_some((
                    None,
                    block.block_type,
                    room.bots.is_protected(target),
                    true,
                ))
            })
        else {
            continue;
        };
        if protected
            || mode.and_then(|mode| mode.participant_alive(target)) == Some(false)
            || !crate::arena::combat::bomb_plane_flight::hostile(room, owner, target, robot, now)
            || has_active_shield(room, target)
        {
            continue;
        }
        let Some(center) = room.target_block_center(target, hit.block_hash) else {
            continue;
        };
        let start = ray_start(origin, center);
        if scene
            .bounds()
            .is_none_or(|bounds| !bounds.contains(start) || !bounds.contains(center))
            || crate::arena_builder_visibility::builder_blocks_line(
                room.map_scene_id(),
                start,
                center,
                builders.iter().copied(),
            )
            || scene
                .sweep(start, center)
                .and_then(|impact| impact.target)
                .is_none_or(|first| {
                    first.player != target || first.block != u64::from(hit.block_hash)
                })
        {
            continue;
        }
        let damage = if combat::is_core(block_type) {
            PRIVATE_CORE_DAMAGE
        } else {
            PRIVATE_MODULE_DAMAGE
        };
        let outcome = match ticket {
            Some(ticket) => room.resolve_member_hit(
                ticket,
                hit.block_hash,
                damage,
                b"damage_1041",
                owner,
                origin,
                break_core,
                catalog,
            ),
            None => room.resolve_bot_hit_from(
                owner,
                target,
                hit.block_hash,
                damage,
                b"damage_1041",
                break_core,
                catalog,
            ),
        };
        if let Some(outcome) = outcome {
            hits.push(outcome);
        }
    }
    (hits, None)
}

impl IdentityCore {
    fn remote_cleanup_dispatch(
        &mut self,
        room: RoomId,
        local: MemberId,
        cleanup: RemoteBombCleanup,
    ) -> Result<RemoteBombDispatch, IdentityError> {
        for frame in &cleanup.frames {
            self.broadcast_room(room, frame.clone(), Some(local))?;
        }
        Ok(RemoteBombDispatch {
            frames: cleanup.frames.into_iter().map(encoded_response).collect(),
            events: cleanup.events,
        })
    }

    /// Intercept Game1025/1028 before the hero-only gameplay handler. A
    /// registered flight alone is not control, so it returns `None` there.
    pub(super) fn route_remote_bomb_gameplay(
        &mut self,
        schedule: &mut RemoteBombSchedule,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
        now: Instant,
    ) -> Result<Option<RemoteBombDispatch>, IdentityError> {
        if !matches!(
            message_id,
            client_gameplay::MSG_INPUT_SYNC | client_gameplay::MSG_SYNC_CLIENT_PHYSICS
        ) {
            return Ok(None);
        }
        let Some(room_id) = game.arena else {
            return Ok(None);
        };
        let owner = game.player.get() as u64;
        let Some(state) = schedule.rooms.get(&room_id) else {
            return Ok(None);
        };
        if !state.controls.contains_owner(owner) {
            return Ok(None);
        }
        let state_scene = state.scene_id;
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(None);
        };
        let scene = room.scene_id();
        let source = state
            .sources
            .get(&owner)
            .copied()
            .ok_or(IdentityError::WrongPhase)?;
        if state_scene != scene {
            let cleanup = schedule.invalidate_owner(room_id, state_scene, owner);
            return Ok(Some(RemoteBombDispatch {
                frames: Vec::new(),
                events: cleanup.events,
            }));
        }
        let valid = self.held_weapons_allowed(room_id)
            && session_can_control(Some(game), room_id)
            && owner_present(
                room,
                self.mode_matches.get(&room_id),
                game.ticket,
                owner,
                source,
            );
        if !valid {
            let cleanup = schedule.invalidate_owner(room_id, state_scene, owner);
            return self
                .remote_cleanup_dispatch(room_id, game.ticket, cleanup)
                .map(Some);
        }
        if state.controls.controlled(scene, owner, now).is_none() {
            let cleanup = schedule.expire_room(room_id, now);
            return self
                .remote_cleanup_dispatch(room_id, game.ticket, cleanup)
                .map(Some);
        }
        let action =
            client_gameplay::decode(message_id, payload).map_err(|_| IdentityError::Protocol)?;
        match action {
            Action::InputSync(input) => {
                let permitted = schedule.rooms.get(&room_id).is_some_and(|state| {
                    state
                        .controls
                        .permits_input(scene, owner, input.target_guid, now)
                });
                if !permitted {
                    // A delayed hero input can arrive across the camera switch.
                    // Consume it without allowing it to operate the robot.
                    eprintln!("remote bomb ignored input for another target in room {room_id}");
                }
            }
            Action::ClientPhysics(pose) => {
                let body = schedule
                    .rooms
                    .get_mut(&room_id)
                    .expect("active room checked")
                    .controls
                    .update_pose(scene, owner, pose, now)
                    .map_err(|error| {
                        eprintln!("remote bomb rejected pose in room {room_id}: {error:?}");
                        IdentityError::Protocol
                    })?;
                self.broadcast_room(room_id, body, Some(game.ticket))?;
            }
            _ => unreachable!("only 1025 and 1028 enter this route"),
        }
        Ok(Some(RemoteBombDispatch {
            frames: Vec::new(),
            events: Vec::new(),
        }))
    }

    /// Intercept the native 5041 only when it names this session's actual
    /// controlled 1041. All other requests remain with `game_bomb_self`.
    pub(super) fn route_remote_bomb_detonation(
        &mut self,
        schedule: &mut RemoteBombSchedule,
        game: &GameSession,
        payload: &[u8],
        now: Instant,
    ) -> Result<Option<RemoteBombDispatch>, IdentityError> {
        let Some((robot, block)) = arena_skills::decode_bomb_self(payload) else {
            return Ok(None);
        };
        let Some(room_id) = game.arena else {
            return Ok(None);
        };
        let owner = game.player.get() as u64;
        let Some(state) = schedule.rooms.get(&room_id) else {
            return Ok(None);
        };
        let state_scene = state.scene_id;
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(None);
        };
        let scene = room.scene_id();
        if state_scene != scene {
            let cleanup = schedule.invalidate_owner(room_id, state_scene, owner);
            return Ok(Some(RemoteBombDispatch {
                frames: Vec::new(),
                events: cleanup.events,
            }));
        }
        if state
            .controls
            .robot(scene, robot)
            .is_none_or(|bomb| bomb.owner != owner)
        {
            return Ok(None);
        }
        let source = state
            .sources
            .get(&owner)
            .copied()
            .ok_or(IdentityError::WrongPhase)?;
        let valid = self.held_weapons_allowed(room_id)
            && session_can_control(Some(game), room_id)
            && owner_present(
                room,
                self.mode_matches.get(&room_id),
                game.ticket,
                owner,
                source,
            );
        if !valid {
            let cleanup = schedule.invalidate_owner(room_id, state_scene, owner);
            return self
                .remote_cleanup_dispatch(room_id, game.ticket, cleanup)
                .map(Some);
        }
        if state.controls.controlled(scene, owner, now).is_none() {
            let cleanup = schedule.expire_room(room_id, now);
            return self
                .remote_cleanup_dispatch(room_id, game.ticket, cleanup)
                .map(Some);
        }
        let end = {
            let state = schedule
                .rooms
                .get_mut(&room_id)
                .expect("active room checked");
            match state.controls.detonate(scene, owner, robot, block, now) {
                Ok(end) => {
                    state.sources.remove(&owner);
                    end
                }
                Err(RemoteBombError::WrongTarget) => {
                    eprintln!("remote bomb ignored mismatched 1041 block in room {room_id}");
                    return Ok(Some(RemoteBombDispatch {
                        frames: Vec::new(),
                        events: Vec::new(),
                    }));
                }
                Err(error) => {
                    eprintln!("remote bomb detonation rejected in room {room_id}: {error:?}");
                    return Ok(Some(RemoteBombDispatch {
                        frames: Vec::new(),
                        events: Vec::new(),
                    }));
                }
            }
        };
        if schedule.rooms.get(&room_id).is_some_and(RemoteRoom::empty) {
            schedule.rooms.remove(&room_id);
        }
        let geometry = self
            .rooms
            .get(room_id)
            .and_then(|room| room.geometry.clone())
            .unwrap_or_else(|| self.arena_geometry.clone());
        let (hits, blast_issue) = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            blast_hits(
                room,
                self.mode_matches.get(&room_id),
                self.skill_placements.get(&room_id),
                &geometry,
                &self.config.combat,
                owner,
                end.bomb.pose.pos,
                now,
            )
        };
        let hit_count = hits.len();
        let removal = end.removal_frame();
        self.broadcast_room(room_id, removal.clone(), Some(game.ticket))?;
        let mut frames = vec![encoded_response(removal)];
        let event = RemoteBombEvent::ControlEnded {
            owner,
            robot,
            position: end.bomb.pose.pos,
            reason: RemoteControlEnd::Detonated,
            hits: hit_count,
            blast_issue,
        };
        if !hits.is_empty() {
            let tick_time = unix_millis()? as f64 / 1000.0;
            for hit in hits {
                let tick = self.room_hit_tick(
                    room_id,
                    hit,
                    DamageSource::shot_by(owner, SOURCE_WEAPON),
                    tick_time,
                )?;
                frames.extend(self.apply_arena_tick(room_id, Some(game.ticket), tick)?);
            }
        }
        Ok(Some(RemoteBombDispatch {
            frames,
            events: vec![event],
        }))
    }

    /// Drive each live flight once per room tick and expire controls without
    /// treating timeout or departure as an explosion.
    pub(super) fn tick_remote_bombs(
        &mut self,
        schedule: &mut RemoteBombSchedule,
        now: Instant,
    ) -> Result<Vec<RemoteBombEvent>, IdentityError> {
        let mut events = Vec::new();
        let room_ids: Vec<_> = schedule.rooms.keys().copied().collect();
        for room_id in room_ids {
            let Some(mut state) = schedule.rooms.remove(&room_id) else {
                continue;
            };
            let allowed = self.held_weapons_allowed(room_id);
            let mode = self.mode_matches.get(&room_id);
            let Some(room) = self.rooms.get_mut(room_id) else {
                for end in state.controls.clear_round() {
                    events.push(control_event(&end));
                }
                for mut slot in state.flights {
                    if let Some(end) = slot.flight.cancel() {
                        events.push(RemoteBombEvent::FlightEnded {
                            owner: end.owner,
                            projectile: end.projectile_guid,
                            kind: end.kind,
                        });
                    }
                }
                continue;
            };
            let same_scene = room.scene_id() == state.scene_id;
            let running = allowed
                && room.accepting_entrants
                && same_scene
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            let mut frames = Vec::new();
            let mut removed = BTreeSet::new();
            if running {
                for (&owner, &source) in &state.sources {
                    let ticket = room.members.iter().find_map(|(ticket, member)| {
                        (member.player.id.get() as u64 == owner).then_some(*ticket)
                    });
                    let valid = ticket.is_some_and(|ticket| {
                        owner_present(room, mode, ticket, owner, source)
                            && session_can_control(
                                self.game_sessions.get(&ticket).and_then(Option::as_ref),
                                room_id,
                            )
                    });
                    if !valid {
                        removed.insert(owner);
                    }
                }
            }
            for owner in &removed {
                state.sources.remove(owner);
                if let Some(end) = state.controls.remove_owner(state.scene_id, *owner) {
                    frames.push(ArenaFrame {
                        to: None,
                        body: end.removal_frame(),
                    });
                    let mut event = control_event(&end);
                    if let RemoteBombEvent::ControlEnded { reason, .. } = &mut event {
                        *reason = RemoteControlEnd::OwnerUnavailable;
                    }
                    events.push(event);
                }
            }
            if !running {
                for end in state.controls.clear_round() {
                    state.sources.remove(&end.bomb.owner);
                    frames.push(ArenaFrame {
                        to: None,
                        body: end.removal_frame(),
                    });
                    events.push(control_event(&end));
                }
            } else {
                for end in state.controls.expire(now) {
                    state.sources.remove(&end.bomb.owner);
                    frames.push(ArenaFrame {
                        to: None,
                        body: end.removal_frame(),
                    });
                    events.push(control_event(&end));
                }
            }

            let mesh = if running && !state.flights.is_empty() {
                let geometry = room
                    .geometry
                    .clone()
                    .unwrap_or_else(|| self.arena_geometry.clone());
                room.munitions.ensure_mesh(&geometry)
            } else {
                None
            };
            let tanks = mesh.as_ref().map(|_| Arc::new(munition_tanks(room)));
            for mut slot in std::mem::take(&mut state.flights) {
                let owner = slot.flight.owner();
                if removed.contains(&owner) || !running || mesh.is_none() {
                    if running && mesh.is_none() && !removed.contains(&owner) {
                        eprintln!("remote bomb flight cancelled: room {room_id} has no scene mesh");
                    }
                    if let Some(end) = slot.flight.cancel() {
                        frames.push(ArenaFrame {
                            to: None,
                            body: end.removal_frame(),
                        });
                        events.push(RemoteBombEvent::FlightEnded {
                            owner,
                            projectile: end.projectile_guid,
                            kind: end.kind,
                        });
                    }
                    state.sources.remove(&owner);
                    continue;
                }
                let mut scene =
                    MunitionScene::from_shared(Arc::clone(mesh.as_ref().expect("mesh checked")));
                scene.set_shared_tanks(Arc::clone(tanks.as_ref().expect("tanks accompany mesh")));
                scene.ignore_player(Some(owner));
                slot.frame_cnt = slot.frame_cnt.wrapping_add(1);
                let tick = match slot.flight.advance(&scene, now, slot.frame_cnt) {
                    Ok(tick) => tick,
                    Err(RemoteBombError::NonMonotonicTime) => {
                        slot.frame_cnt = slot.frame_cnt.wrapping_sub(1);
                        state.flights.push(slot);
                        continue;
                    }
                    Err(error) => {
                        eprintln!("remote bomb flight failed in room {room_id}: {error:?}");
                        if let Some(end) = slot.flight.cancel() {
                            frames.push(ArenaFrame {
                                to: None,
                                body: end.removal_frame(),
                            });
                            events.push(RemoteBombEvent::FlightEnded {
                                owner,
                                projectile: end.projectile_guid,
                                kind: end.kind,
                            });
                        }
                        state.sources.remove(&owner);
                        continue;
                    }
                };
                if tick.end.is_some() || slot.frame_cnt % 2 == 0 {
                    let stride = slot
                        .frame_cnt
                        .wrapping_sub(slot.last_sent_frame)
                        .clamp(1, 255) as u8;
                    slot.last_sent_frame = slot.frame_cnt;
                    frames.push(ArenaFrame {
                        to: None,
                        body: arena_messages::physics_interval(
                            slot.flight.projectile_guid(),
                            &tick.pose,
                            stride,
                        ),
                    });
                }
                let Some(end) = tick.end else {
                    state.flights.push(slot);
                    continue;
                };
                frames.push(ArenaFrame {
                    to: None,
                    body: end.removal_frame(),
                });
                events.push(RemoteBombEvent::FlightEnded {
                    owner,
                    projectile: end.projectile_guid,
                    kind: end.kind,
                });
                if end.scene_id != room.scene_id()
                    || !matches!(
                        end.kind,
                        FlightEndKind::Contact { .. } | FlightEndKind::Expired
                    )
                {
                    state.sources.remove(&owner);
                    continue;
                }
                match state.controls.deploy(
                    end,
                    &self.config.combat,
                    self.config.arena_collision_id,
                    now,
                ) {
                    Ok(output) => {
                        frames.extend(
                            output
                                .broadcast
                                .into_iter()
                                .map(|body| ArenaFrame { to: None, body }),
                        );
                        frames.push(ArenaFrame {
                            to: Some(owner),
                            body: output.owner,
                        });
                    }
                    Err(error) => {
                        eprintln!("remote bomb deployment failed in room {room_id}: {error:?}");
                        state.sources.remove(&owner);
                    }
                }
            }
            let deliveries = if same_scene {
                Self::split_arena_frames(room, frames, None).1
            } else {
                Vec::new()
            };
            if !state.empty() {
                schedule.rooms.insert(room_id, state);
            }
            for (ticket, frames) in deliveries {
                self.deliver(ticket, frames)?;
            }
        }
        Ok(events)
    }
}


