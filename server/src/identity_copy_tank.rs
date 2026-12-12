//! Room integration for 3111060. Nothing is written to a garage record.
//!
//! Only the recovered duration, energy rate and wire layouts are original
//! data. Admission, visibility, energy consumption, HP and shield accounting
//! are explicitly private-server choices; original cast captures are absent.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use crate::arena::combat::{
    self, BarrelSnapshot, CombatCatalog, CombatRequest, EquipmentControl, SkillState,
};
use crate::arena::volley::munition_tanks;
use crate::arena::{ArenaMember, ArenaRoom, MemberId, Participation};
use crate::arena_copy_tank::{self as copy, CopyEnergy};
use crate::arena_geometry::ArenaGeometry;
use crate::arena_infinite::ArenaFrame;
use crate::arena_messages;
use crate::arena_skills::PlacedSkills;
use crate::combat_shield::OrdinaryShieldLedger;
use crate::munitions::SceneSweep;
use crate::trial_messages::{BlueprintData, TankUpdateSource};
use crate::{combat_status, fields, wire};

use super::identity_guide_3604010::RoomScene;

#[derive(Debug)]
pub(crate) enum CopyError {
    InvalidRequest,
    InvalidOwner,
    InvalidTarget,
    NotReady,
    AlreadyActive,
    SceneUnavailable,
    Blocked,
    InvalidBlueprint,
    Encoding,
}

struct SavedVehicle {
    plan: BlueprintData,
    repair_plan: BlueprintData,
    health: BTreeMap<u32, combat::BlockHealth>,
    shields: OrdinaryShieldLedger,
    skills: BTreeMap<u64, SkillState>,
    barrels: BTreeMap<u64, BarrelSnapshot>,
}

struct ActiveCopy {
    owner: u64,
    skin: u32,
    deadline: Instant,
    energy_per_second: f32,
    source_is_mode_copy: bool,
    copy_hp: u64,
    copy_shield: f32,
    saved: SavedVehicle,
}

pub(crate) struct PreparedCopy {
    ticket: MemberId,
    owner: u64,
    skin: u32,
    energy_per_second: f32,
    source_is_mode_copy: bool,
    original: BlueprintData,
    copied: BlueprintData,
    hp: BTreeMap<u32, combat::BlockHealth>,
    update: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyEnd {
    Manual,
    Expired,
    Death,
    Leave,
    RoomEnd,
}

#[derive(Default)]
pub(crate) struct RoomCopyTanks {
    active: BTreeMap<MemberId, ActiveCopy>,
    energy: BTreeMap<MemberId, CopyEnergy>,
    gravity_outputs: Vec<crate::arena_gravity_gun::GravityOutput>,
}

fn broadcast(body: Vec<u8>) -> ArenaFrame {
    ArenaFrame { to: None, body }
}

fn unicast(owner: u64, body: Vec<u8>) -> ArenaFrame {
    ArenaFrame {
        to: Some(owner),
        body,
    }
}

fn copy_block(
    member: &ArenaMember,
    catalog: &CombatCatalog,
    match_type: u16,
) -> Option<(u64, f32)> {
    member
        .plan
        .plan
        .iter()
        .find_map(|block| {
            if !copy::is_copy_block(block.block_type)
                || !member
                    .health
                    .values()
                    .any(|hp| hp.block_guid == block.id && hp.hp > 0)
            {
                return None;
            }
            let weapon = catalog.weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                EquipmentControl::Player,
            )?;
            copy::player_energy_rate(block.block_type, weapon.weapon_type_id, match_type)
                .map(|rate| (block.id, rate))
        })
}

/// The copied vehicle keeps its owner's copy-energy ledger. When it is
/// a pk-battle 3104020 vehicle, show that real temporary block in Game371.
pub(crate) fn copied_cluster_button(member: &ArenaMember, catalog: &CombatCatalog, match_type: u16) -> Option<u64> {
    if !matches!(match_type, 1200..=1202) {
        return None;
    }
    let garage = crate::blueprints::garage_mode(member.plan.id);
    member.plan.plan.iter().find_map(|block| {
        (block.block_type == crate::arena_cluster_tracker::WEAPON_TYPE
            && member.health.values().any(|hp| hp.block_guid == block.id && hp.hp > 0)
            && catalog.weapon(garage, block, EquipmentControl::Player)
                .is_some_and(|weapon| weapon.weapon_type_id == crate::arena_cluster_tracker::VARIANT_SKILL))
            .then_some(block.id)
    })
}

fn energy_frames(owner: u64, block: Option<u64>, energy: f32) -> Vec<ArenaFrame> {
    let mut frame = wire::encode_message_id(368).expect("original Game368");
    frame.extend(fields::encode_u64(owner));
    frame.extend(fields::encode_f32(energy));
    vec![
        unicast(owner, frame),
        unicast(
            owner,
            arena_messages::skill_ult_ready_state_sync(
                owner,
                &block.into_iter().collect::<Vec<_>>(),
                u8::from(energy >= copy::ENERGY_MAX),
            ),
        ),
    ]
}

fn vehicle_update(
    owner: u64,
    plan: &BlueprintData,
    catalog: &CombatCatalog,
) -> Result<Vec<u8>, CopyError> {
    arena_messages::update_tank_plan(
        owner,
        plan,
        arena_messages::plan_mass(catalog, plan),
        TankUpdateSource::Copy6,
        catalog,
        crate::blueprints::garage_mode(plan.id),
    )
    .map_err(|_| CopyError::Encoding)
}

fn health_frames(owner: u64, member: &ArenaMember) -> Vec<ArenaFrame> {
    let mut frames = Vec::new();
    for (&hash, health) in &member.health {
        frames.push(broadcast(arena_messages::combat_hp(owner, hash, health.hp)));
        frames.push(broadcast(arena_messages::combat_hp_status(
            owner,
            hash,
            combat::hp_status(health.hp, health.max_hp),
        )));
        if let Some(pool) = member.shields.get(hash) {
            frames.push(broadcast(arena_messages::combat_sync_shield(
                owner,
                hash,
                pool.enabled && pool.remaining > 0.0,
                pool.status(),
            )));
        }
    }
    frames
}

/// Stop only continuous equipment bound to the vehicle being replaced.
/// Bomb-plane flights and independent munitions remain in their own ledgers.
fn release_vehicle_actions(
    room: &mut ArenaRoom,
    ticket: MemberId,
    now: Instant,
) -> (
    Vec<ArenaFrame>,
    Vec<crate::arena_gravity_gun::GravityOutput>,
) {
    let Some(member) = room.members.get(&ticket) else {
        return (Vec::new(), Vec::new());
    };
    let owner = member.player.id.get() as u64;
    let frame = member.snapshot.frame_cnt;
    let blocks: Vec<_> = member.plan.plan.iter().map(|block| block.id).collect();
    let mut frames = Vec::new();
    let mut gravity_outputs = Vec::new();
    for block in blocks {
        if !room.gravity_guns.contains(ticket, block) {
            continue;
        }
        let mut output = room.gravity_guns.cancel(ticket, block);
        for finished in output.finished.drain(..) {
            if let Some(state) = room
                .members
                .get_mut(&ticket)
                .and_then(|member| member.skills.get_mut(&finished.block))
            {
                state.stop(&finished.config, now);
            }
            frames.push(unicast(owner, combat::block_message(345, finished.block)));
            let disabled = combat::block_message(367, finished.block);
            frames.extend(room.members.values().filter_map(|member| {
                let guid = member.player.id.get() as u64;
                (member.entered && guid != owner).then(|| unicast(guid, disabled.clone()))
            }));
            if let Some(cd) = finished.config.release_cooldown() {
                frames.push(unicast(
                    owner,
                    arena_messages::skill_cd_start(finished.block, cd),
                ));
            }
        }
        gravity_outputs.push(output);
    }
    let ids: Vec<_> = room
        .forces
        .iter()
        .filter_map(|(&id, force)| (force.owner == ticket).then_some(id))
        .collect();
    for id in ids {
        if let Some(force) = room.forces.remove(&id)
            && let Some(window) = force.window
        {
            let end = force.ended_at.unwrap_or(window.frame_end);
            if end >= window.frame_begin {
                frames.push(unicast(
                    owner,
                    arena_messages::del_server_continuous_force(
                        id,
                        end,
                        frame.clamp(window.frame_begin, end),
                    ),
                ));
            }
        }
    }
    room.fireguns.clear_owner(ticket);
    room.bomb_planes.clear(ticket);
    let tether = room.tethers.remove_owner(ticket, frame, now);
    frames.extend(tether.broadcast.into_iter().map(broadcast));
    for target in tether.targeted {
        if let Some(member) = room.members.get(&target.owner) {
            frames.push(unicast(member.player.id.get() as u64, target.body));
        }
    }
    for issue in tether.issues {
        eprintln!("copy vehicle tether cleanup: {issue:?}");
    }
    (frames, gravity_outputs)
}

impl RoomCopyTanks {
    pub(crate) fn is_active(&self, ticket: MemberId) -> bool {
        self.active.contains_key(&ticket)
    }

    /// These methods are only used while the member is in its copied vehicle.
    pub(crate) fn active_ultimate_ready(&self, ticket: MemberId) -> bool {
        self.active.contains_key(&ticket)
            && self.energy.get(&ticket).is_some_and(CopyEnergy::ready)
    }

    pub(crate) fn active_ultimate_ready_owner(&self, owner: u64) -> bool {
        self.active.iter().any(|(&ticket, active)| {
            active.owner == owner && self.active_ultimate_ready(ticket)
        })
    }

    pub(crate) fn consume_active_ultimate(&mut self, ticket: MemberId) -> Option<u64> {
        let owner = self.active.get(&ticket)?.owner;
        let energy = self.energy.get_mut(&ticket)?;
        if !energy.ready() {
            return None;
        }
        energy.amount = 0.0;
        Some(owner)
    }

    /// Credit only the 3111061 source selected by this room's existing copy
    /// ledger. A transformed vehicle retains the source selected at cast.
    pub(crate) fn credit_settlement(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        attacker: u64,
        damage: u32,
        kills: u32,
        now: Instant,
    ) -> Vec<ArenaFrame> {
        if attacker == 0 || (damage == 0 && kills == 0) {
            return Vec::new();
        }
        let Some((&ticket, member)) = room.members.iter().find(|(_, member)| {
            member.player.id.get() as u64 == attacker
                && member.entered
                && member.participation == Participation::Combat
                && !member.dismantled
        }) else {
            return Vec::new();
        };
        let block = copy_block(member, catalog, room.match_type());
        let active = self.active.get(&ticket);
        let is_mode_copy = active.map_or_else(
            || {
                block.is_some_and(|(guid, _)| {
                    member.plan.plan.iter().any(|item| {
                        item.id == guid && item.block_type == copy::MODE_BLOCK_TYPE
                    })
                })
            },
            |active| active.source_is_mode_copy,
        );
        if !is_mode_copy {
            return Vec::new();
        }
        let Some(rate) = active
            .map(|active| active.energy_per_second)
            .or_else(|| block.map(|(_, rate)| rate))
        else {
            return Vec::new();
        };
        let display_block = block.map(|(guid, _)| guid).or_else(|| {
            active.and_then(|_| copied_cluster_button(member, catalog, room.match_type()))
        });
        let energy = self.energy.entry(ticket).or_insert_with(|| CopyEnergy::new(now, rate));
        let before = energy.amount;
        energy.set_rate(now, rate);
        energy.amount = (energy.amount + damage as f32 * 0.002 + kills as f32 * 8.6)
            .min(copy::ENERGY_MAX);
        if energy.amount == before {
            Vec::new()
        } else {
            energy_frames(attacker, display_block, energy.amount)
        }
    }

    /// The identity layer must deliver these through its existing gravity-gun
    /// output path, including football release and target state messages.
    pub(crate) fn take_gravity_outputs(&mut self) -> Vec<crate::arena_gravity_gun::GravityOutput> {
        std::mem::take(&mut self.gravity_outputs)
    }

    /// Refresh on the normal room clock, including while the caster is copied.
    /// The caller must retain this state in the room and broadcast the frames.
    pub(crate) fn tick(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        now: Instant,
    ) -> Result<Vec<ArenaFrame>, CopyError> {
        let mut frames = Vec::new();
        let members: Vec<_> = room
            .members
            .iter()
            .filter_map(|(&ticket, member)| {
                let block = copy_block(member, catalog, room.match_type());
                let rate = self.active.get(&ticket)
                    .map(|active| active.energy_per_second)
                    .or_else(|| block.map(|(_, rate)| rate))?;
                let display_block = block.map(|(id, _)| id).or_else(|| {
                    self.active.get(&ticket).and_then(|_| copied_cluster_button(member, catalog, room.match_type()))
                });
                (member.entered
                    && member.participation == Participation::Combat)
                .then_some((ticket, member.player.id.get() as u64, display_block, rate))
            })
            .collect();
        for (ticket, owner, block, rate) in members {
            let energy = self
                .energy
                .entry(ticket)
                .or_insert_with(|| CopyEnergy::new(now, rate));
            let old = energy.amount;
            energy.set_rate(now, rate);
            if old == 0.0
                || energy.amount.floor() != old.floor()
                || (old < copy::ENERGY_MAX && energy.ready())
            {
                frames.extend(energy_frames(owner, block, energy.amount));
            }
        }
        let ended: Vec<_> = self
            .active
            .iter()
            .filter_map(|(&ticket, active)| {
                let member = room.members.get(&ticket);
                let dead = member.is_none_or(|m| {
                    m.dismantled
                        || m.participation != Participation::Combat
                        || !copy::has_live_core(&m.health)
                }) || !combat::bomb_plane_flight::alive(room, active.owner);
                if dead {
                    Some((ticket, CopyEnd::Death))
                } else if now >= active.deadline {
                    Some((ticket, CopyEnd::Expired))
                } else if !room.accepting_entrants {
                    Some((ticket, CopyEnd::RoomEnd))
                } else {
                    None
                }
            })
            .collect();
        for (ticket, reason) in ended {
            frames.extend(self.restore(room, catalog, ticket, reason, now)?);
        }
        Ok(frames)
    }

    /// Validate the real target and pre-encode Game1000 before normal 3041
    /// admission. This does not change energy or the live vehicle.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare<F>(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        request: &CombatRequest,
        fallback: &ArenaGeometry,
        placements: Option<&PlacedSkills>,
        now: Instant,
        online: F,
    ) -> Result<PreparedCopy, CopyError>
    where
        F: Fn(MemberId) -> bool,
    {
        let CombatRequest::Skill {
            tank_guid,
            block_guid,
            extra_kwargs,
        } = request
        else {
            return Err(CopyError::InvalidRequest);
        };
        let target = extra_kwargs
            .get("target_list")
            .and_then(serde_json::Value::as_array)
            .filter(|targets| targets.len() == 1)
            .and_then(|targets| targets[0].as_u64())
            .filter(|target| *target != 0 && *target != *tank_guid)
            .ok_or(CopyError::InvalidTarget)?;
        if self.active.contains_key(&ticket) {
            return Err(CopyError::AlreadyActive);
        }
        let owner = room.members.get(&ticket).ok_or(CopyError::InvalidOwner)?;
        if owner.player.id.get() as u64 != *tank_guid
            || !online(ticket)
            || !owner.entered
            || owner.dismantled
            || owner.participation != Participation::Combat
            || !copy::has_live_core(&owner.health)
            || !combat::bomb_plane_flight::alive(room, *tank_guid)
            || copy_block(owner, catalog, room.match_type()).map(|(id, _)| id) != Some(*block_guid)
        {
            return Err(CopyError::InvalidOwner);
        }
        let source = owner
            .plan
            .plan
            .iter()
            .find(|block| block.id == *block_guid)
            .ok_or(CopyError::InvalidOwner)?;
        let equipped = catalog
            .weapon(
                crate::blueprints::garage_mode(owner.plan.id),
                source,
                EquipmentControl::Player,
            )
            .ok_or(CopyError::InvalidOwner)?;
        let energy_per_second = copy::player_energy_rate(
            source.block_type,
            equipped.weapon_type_id,
            room.match_type(),
        )
        .ok_or(CopyError::InvalidOwner)?;
        let source_is_mode_copy = source.block_type == copy::MODE_BLOCK_TYPE
            && equipped.weapon_type_id == copy::MODE_BLOCK_TYPE;
        let energy = self
            .energy
            .entry(ticket)
            .or_insert_with(|| CopyEnergy::new(now, energy_per_second));
        energy.set_rate(now, energy_per_second);
        if !energy.ready() {
            return Err(CopyError::NotReady);
        }
        let owner_pos = owner.snapshot.pos;
        let original = owner.plan.clone();
        let owner_health = owner.health.clone();
        // The repair plan includes blocks already destroyed in this life.
        // Excluding them would make a damaged caster appear to have full HP.
        let original_maximum = copy::health_total(
            &catalog
                .initial_health(
                    crate::blueprints::garage_mode(owner.repair_plan.id),
                    &owner.repair_plan,
                )
                .map_err(|_| CopyError::InvalidBlueprint)?,
        )
        .1;
        let skin = crate::arena_skills::block_skin_type(&owner.plan, *block_guid);
        let (target_plan, target_health, target_pos) = if let Some((&other_ticket, other)) = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == target)
        {
            if !online(other_ticket)
                || !other.entered
                || other.dismantled
                || other.participation != Participation::Combat
                || !copy::has_live_core(&other.health)
                || !combat::bomb_plane_flight::alive(room, target)
            {
                return Err(CopyError::InvalidTarget);
            }
            (other.plan.clone(), other.health.clone(), other.snapshot.pos)
        } else {
            let bot = room.bots.actor(target).ok_or(CopyError::InvalidTarget)?;
            let hp = room.bots.health(target).ok_or(CopyError::InvalidTarget)?;
            if !copy::has_live_core(hp) || !combat::bomb_plane_flight::alive(room, target) {
                return Err(CopyError::InvalidTarget);
            }
            (bot.blueprint().clone(), hp.clone(), bot.snapshot().pos)
        };
        let distance = (0..3)
            .map(|i| (owner_pos[i] - target_pos[i]).powi(2))
            .sum::<f32>()
            .sqrt();
        if !distance.is_finite() || distance > copy::LOCK_DISTANCE {
            return Err(CopyError::InvalidTarget);
        }
        let geometry = room.geometry.as_deref().unwrap_or(fallback);
        let mesh = room
            .munitions
            .ensure_mesh(geometry)
            .ok_or(CopyError::SceneUnavailable)?;
        let scene = RoomScene::new(
            room,
            mesh,
            Arc::new(munition_tanks(room)),
            placements,
            *tank_guid,
        );
        if scene
            .bounds()
            .is_some_and(|bounds| !bounds.contains(owner_pos) || !bounds.contains(target_pos))
        {
            return Err(CopyError::SceneUnavailable);
        }
        if scene
            .sweep(owner_pos, target_pos)
            .is_some_and(|hit| hit.target.is_none_or(|hit| hit.player != target))
        {
            return Err(CopyError::Blocked);
        }
        let copied = copy::copy_live_plan(&target_plan, &target_health, original.id);
        let hp = copy::initial_copy_health(catalog, &copied, &owner_health, original_maximum)
            .map_err(|_| CopyError::InvalidBlueprint)?;
        if !copy::has_live_core(&hp) {
            return Err(CopyError::InvalidBlueprint);
        }
        let update = vehicle_update(*tank_guid, &copied, catalog)?;
        Ok(PreparedCopy {
            ticket,
            owner: *tank_guid,
            skin,
            energy_per_second,
            source_is_mode_copy,
            original,
            copied,
            hp,
            update,
        })
    }

    /// Call only after the exact ordinary 3041 has produced Game1047.
    pub(crate) fn commit(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        prepared: PreparedCopy,
        now: Instant,
    ) -> Result<Vec<ArenaFrame>, CopyError> {
        if self.active.contains_key(&prepared.ticket) {
            return Err(CopyError::AlreadyActive);
        }
        let energy = self
            .energy
            .get_mut(&prepared.ticket)
            .ok_or(CopyError::NotReady)?;
        energy.set_rate(now, prepared.energy_per_second);
        if !energy.ready() {
            return Err(CopyError::NotReady);
        }
        let original_valid = room.members.get(&prepared.ticket).is_some_and(|member| {
            member.plan == prepared.original && copy::has_live_core(&member.health)
        });
        if !original_valid {
            return Err(CopyError::InvalidOwner);
        }
        let active_force_blocks: std::collections::BTreeSet<u64> = room
            .forces
            .values()
            .filter(|force| force.owner == prepared.ticket && force.ended_at.is_none())
            .map(|force| force.block_guid)
            .chain(
                room.fireguns
                    .keys()
                    .filter_map(|(owner, block)| (owner == prepared.ticket).then_some(block)),
            )
            .chain(room.bomb_planes.get(prepared.ticket).map(|cast| cast.block))
            .chain(
                room.members
                    .get(&prepared.ticket)
                    .into_iter()
                    .flat_map(|member| member.plan.plan.iter())
                    .filter_map(|block| {
                        room.gravity_guns
                            .contains(prepared.ticket, block.id)
                            .then_some(block.id)
                    }),
            )
            .collect();
        let (mut frames, gravity) = release_vehicle_actions(room, prepared.ticket, now);
        self.gravity_outputs.extend(gravity);
        let member = room
            .members
            .get_mut(&prepared.ticket)
            .ok_or(CopyError::InvalidOwner)?;
        let mut old_shields = member.shields.clone();
        old_shields.sync_blocks(
            member
                .health
                .iter()
                .map(|(hash, block)| (*hash, block.block_type)),
        );
        let (new_shields, copy_shield) =
            copy::copy_shields(&old_shields, &member.health, &prepared.hp);
        let mut saved = SavedVehicle {
            plan: member.plan.clone(),
            repair_plan: member.repair_plan.clone(),
            health: member.health.clone(),
            shields: old_shields,
            skills: member.skills.clone(),
            barrels: member.barrels.clone(),
        };
        for block in &saved.plan.plan {
            if active_force_blocks.contains(&block.id)
                && let Some(state) = saved.skills.get_mut(&block.id)
                && let Some(weapon) = catalog.weapon(
                    crate::blueprints::garage_mode(saved.plan.id),
                    block,
                    EquipmentControl::Player,
                )
            {
                state.stop(&weapon.config, now);
            }
        }
        let copy_hp = copy::health_total(&prepared.hp).0;
        member.plan = prepared.copied.clone();
        member.beacon.clear();
        room.aero_toggles.remove_owner(prepared.owner);
        room.piercing_rays.clear_member(prepared.ticket);
        member.repair_plan = prepared.copied;
        member.health = prepared.hp;
        member.shields = new_shields;
        member.skills.clear();
        member.barrels.clear();
        energy.amount = 0.0;
        self.active.insert(
            prepared.ticket,
            ActiveCopy {
                owner: prepared.owner,
                skin: prepared.skin,
                deadline: now + copy::DURATION,
                energy_per_second: prepared.energy_per_second,
                source_is_mode_copy: prepared.source_is_mode_copy,
                copy_hp,
                copy_shield,
                saved,
            },
        );
        frames.push(broadcast(prepared.update));
        frames.extend(health_frames(prepared.owner, member));
        frames.push(broadcast(arena_messages::physics_full(
            prepared.owner,
            &member.snapshot,
        )));
        frames.push(unicast(
            prepared.owner,
            arena_messages::combat_blueprint_updated(),
        ));
        frames.push(broadcast(combat_status::encode_buff_add(
            prepared.owner,
            copy::BLOCK_TYPE,
            prepared.skin,
        )));
        frames.extend(energy_frames(prepared.owner, None, energy.amount));
        Ok(frames)
    }

    /// Manual, expiry and room-end restore only living copies. Death leaves
    /// the temporary dead body to the existing score and original respawn path.
    pub(crate) fn restore(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        reason: CopyEnd,
        now: Instant,
    ) -> Result<Vec<ArenaFrame>, CopyError> {
        let match_type = room.match_type();
        let Some(active) = self.active.get(&ticket) else {
            return Ok(Vec::new());
        };
        let living = room.members.get(&ticket).is_some_and(|m| {
            !m.dismantled
                && m.participation == Participation::Combat
                && copy::has_live_core(&m.health)
        }) && combat::bomb_plane_flight::alive(room, active.owner);
        let restore = living && !matches!(reason, CopyEnd::Death | CopyEnd::Leave);
        let prepared = if restore {
            let member = &room.members[&ticket];
            let hp = copy::restore_health(&active.saved.health, active.copy_hp, &member.health);
            let mut plan = active.saved.plan.clone();
            copy::retain_live_blocks(&mut plan, &hp);
            let update = vehicle_update(active.owner, &plan, catalog)?;
            Some((plan, hp, update))
        } else {
            None
        };
        let active = self.active.remove(&ticket).expect("copy is still active");
        let (mut frames, gravity) = if restore {
            release_vehicle_actions(room, ticket, now)
        } else {
            (Vec::new(), Vec::new())
        };
        self.gravity_outputs.extend(gravity);
        frames.push(broadcast(combat_status::encode_buff_del(
            active.owner,
            copy::BLOCK_TYPE,
            active.skin,
        )));
        if let Some((plan, hp, update)) = prepared {
            let member = room
                .members
                .get_mut(&ticket)
                .ok_or(CopyError::InvalidOwner)?;
            member.shields = copy::restore_shields(
                active.saved.shields,
                &hp,
                active.copy_shield,
                &member.shields,
                &member.health,
            );
            member.plan = plan;
            member.beacon.clear();
            room.aero_toggles.remove_owner(active.owner);
            room.piercing_rays.clear_member(ticket);
            member.repair_plan = active.saved.repair_plan;
            member.health = hp;
            member.skills = active.saved.skills;
            member
                .skills
                .retain(|guid, _| member.health.values().any(|hp| hp.block_guid == *guid));
            member.barrels = active.saved.barrels;
            member
                .barrels
                .retain(|guid, _| member.health.values().any(|hp| hp.block_guid == *guid));
            frames.push(broadcast(update));
            frames.extend(health_frames(active.owner, member));
            frames.push(broadcast(arena_messages::physics_full(
                active.owner,
                &member.snapshot,
            )));
            frames.push(unicast(
                active.owner,
                arena_messages::combat_blueprint_updated(),
            ));
            let energy = self
                .energy
                .entry(ticket)
                .or_insert_with(|| CopyEnergy::new(now, active.energy_per_second));
            energy.set_rate(now, active.energy_per_second);
            frames.extend(energy_frames(
                active.owner,
                copy_block(member, catalog, match_type).map(|(id, _)| id),
                energy.amount,
            ));
        } else if reason == CopyEnd::Death {
            if let Some(member) = room.members.get_mut(&ticket) {
                member.repair_plan = active.saved.repair_plan;
            }
        }
        Ok(frames)
    }

    /// Add these to a reconnecting client's entry after its current Game1000.
    pub(crate) fn snapshot(
        &self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        now: Instant,
    ) -> Vec<Vec<u8>> {
        let Some(member) = room.members.get(&ticket) else {
            return Vec::new();
        };
        let owner = member.player.id.get() as u64;
        let mut frames = Vec::new();
        if let Some(active) = self.active.get(&ticket) {
            frames.push(combat_status::encode_buff_add(
                owner,
                copy::BLOCK_TYPE,
                active.skin,
            ));
            frames.push(combat_status::encode_buff_refresh(
                owner,
                copy::BLOCK_TYPE,
                active.deadline.saturating_duration_since(now).as_secs_f32(),
            ));
        }
        if let Some(energy) = self.energy.get(&ticket) {
            frames.extend(
                energy_frames(
                    owner,
                    copy_block(member, catalog, room.match_type()).map(|(id, _)| id)
                        .or_else(|| self.active.get(&ticket).and_then(|_| copied_cluster_button(member, catalog, room.match_type()))),
                    energy.amount,
                )
                    .into_iter()
                    .map(|frame| frame.body),
            );
        }
        frames
    }

    /// Send to an entrant after the ordinary room snapshot has created the
    /// other members' current vehicles. Exclude the entrant if `snapshot`
    /// already supplied its own buff, so the same effect is not added twice.
    pub(crate) fn active_buff_frames(
        &self,
        room: &ArenaRoom,
        exclude: Option<MemberId>,
        now: Instant,
    ) -> Vec<Vec<u8>> {
        self.active
            .iter()
            .filter(|(ticket, _)| Some(**ticket) != exclude)
            .filter_map(|(ticket, active)| {
                let member = room.members.get(ticket)?;
                (member.entered && !member.dismantled).then_some([
                    combat_status::encode_buff_add(active.owner, copy::BLOCK_TYPE, active.skin),
                    combat_status::encode_buff_refresh(
                        active.owner,
                        copy::BLOCK_TYPE,
                        active.deadline.saturating_duration_since(now).as_secs_f32(),
                    ),
                ])
            })
            .flatten()
            .collect()
    }

    /// Call after the corresponding leave/death processing as appropriate.
    pub(crate) fn remove_owner(&mut self, ticket: MemberId) {
        self.active.remove(&ticket);
        self.energy.remove(&ticket);
    }


}
