//! One unarmed practice target for the 3104021 single-player shop preview.
//!
//! This target, its five-block blueprint and its forward placement are private
//! server choices. They are not a claim about the original 402 scene.

use super::{IdentityCore, IdentityError};
use crate::arena::combat::{CombatCatalog, EquipmentControl, bomb_plane_flight};
use crate::arena::{ArenaRoom, MemberId, Participation, RoomId};
use crate::arena_bot_runtime::BotSpawnSlot;
use crate::arena_geometry::{BotGeometryBody, MovingTankBody, blueprint_collision_bounds};
use crate::trial_messages::StaticBlueprintData;

const SOURCE_TANK: u32 = 55_618;
const SOURCE_BLOCK: u32 = 3_104_021;
const TARGET_TEMPLATE: u32 = 54_002;
const PRIVATE_DISTANCE: f32 = 150.0;
const MAX_LOCK_DISTANCE: f32 = 1_000.0;

#[derive(Clone, Copy)]
pub(crate) struct PracticeTarget {
    owner: MemberId,
    source: u64,
    guid: u64,
}

fn live_source(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
) -> bool {
    if room.match_type() != 402
        || room.map_scene_id() != 217
        || room.capacity != 1
        || room.members.len() != 1
        || room.lobby_room_id.is_some()
        || room.party_editor.is_some()
        || !room.accepting_entrants
    {
        return false;
    }
    let Some(member) = room.members.get(&ticket) else {
        return false;
    };
    let owner = member.player.id.get() as u64;
    member.entered
        && !member.dismantled
        && member.participation == Participation::Combat
        && bomb_plane_flight::alive(room, owner)
        && member.plan.plan.iter().any(|block| {
            block.id == block_guid
                && block.block_type == SOURCE_BLOCK
                && member
                    .health
                    .values()
                    .any(|health| health.block_guid == block.id && health.hp > 0)
                && catalog
                    .weapon(
                        crate::blueprints::garage_mode(member.plan.id),
                        block,
                        EquipmentControl::Player,
                    )
                    .is_some_and(|weapon| weapon.weapon_type_id == SOURCE_BLOCK)
        })
}

/// Admit only the unmodified, ephemeral Game4657 preview of tank 55618.
pub(super) fn eligible(room: &ArenaRoom, catalog: &CombatCatalog) -> Option<(MemberId, u64)> {
    if room.match_type() != 402 || room.capacity != 1 || room.members.len() != 1 {
        return None;
    }
    let (&ticket, member) = room.members.iter().next()?;
    let original = crate::world::recovered_tank_blueprint(SOURCE_TANK)?;
    if member.plan.id != 801
        || member.plan.plan.len() != original.plan.len()
        || !member
            .plan
            .plan
            .iter()
            .zip(&original.plan)
            .all(|(live, source)| {
                live.block_type == source.block_type
                    && live.rotation == source.rotation
                    && live.position == source.position
            })
    {
        return None;
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.block_type == SOURCE_BLOCK)?;
    live_source(room, catalog, ticket, block.id).then_some((ticket, block.id))
}

fn still_valid(room: &ArenaRoom, catalog: &CombatCatalog, target: PracticeTarget) -> bool {
    eligible(room, catalog) == Some((target.owner, target.source))
        && bomb_plane_flight::alive(room, target.guid)
        && room
            .bots
            .actor(target.guid)
            .is_some_and(|actor| actor.is_alive())
}

/// Keep five known cells from the training blueprint and remove every weapon,
/// shield, engine and stale skill binding. No persistent blueprint is written.
fn target_blueprint() -> Option<StaticBlueprintData> {
    let mut plan = crate::world::recovered_tank_blueprint(TARGET_TEMPLATE)?;
    plan.plan.retain(|block| {
        let pos = block.position.as_slice();
        (block.block_type == 1001 && pos == [0, 0, 0])
            || (block.block_type == 2010
                && matches!(pos, [-1, 0, 0] | [1, 0, 0] | [0, 0, 1] | [0, 1, 0]))
    });
    plan.skill_plan.clear();
    plan.skin_plans.clear();
    plan.decal_plans.clear();
    plan.trumpet_plans.clear();
    (plan.plan.len() == 5).then_some(plan)
}

impl IdentityCore {
    pub(super) fn reconcile_cluster_showroom_target(
        &mut self,
        room_id: RoomId,
        local: Option<MemberId>,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let catalog = &self.config.combat;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let mut frames = Vec::new();
        if let Some(target) = room.cluster_showroom_target {
            if still_valid(room, catalog, target) {
                // Only the re-entering client needs the full snapshot.
                if local.is_some() {
                    frames = room.bots.entry_frames(catalog).map_err(|error| {
                        eprintln!("showroom target snapshot encoding failed: {error}");
                        IdentityError::Protocol
                    })?;
                    frames.extend(room.bots.initial_physics_frames_for(&[target.guid]));
                }
            } else {
                frames.extend(room.bots.remove(target.guid));
                room.invalidate_life(target.guid);
                room.cluster_showroom_target = None;
            }
        } else if let Some((owner, source)) = eligible(room, catalog) {
            // An unrelated robot is never retired or adopted by this path.
            if !room.bots.guids().is_empty() {
                eprintln!("showroom practice target skipped: room already contains a robot");
                return Ok(Vec::new());
            }
            let Some(plan) = target_blueprint() else {
                eprintln!("showroom practice target skipped: five-cell template unavailable");
                return Ok(Vec::new());
            };
            let policy = Self::bot_spawn_policy(
                room,
                &plan,
                catalog,
                crate::blueprints::garage_mode(plan.id),
                1,
                self.config.arena_collision_id,
                self.bot_preferred_distance,
                self.bot_distance_tolerance,
                true,
                Vec::new(),
            )?;
            let Some(geometry) = room.geometry.as_deref() else {
                eprintln!("showroom practice target skipped: scene 217 geometry unavailable");
                return Ok(Vec::new());
            };
            let mut initial = room.world.initial_snapshot();
            let Some(ground) = geometry.ground_under([
                initial.pos[0],
                initial.pos[1] + 100.0,
                initial.pos[2] + PRIVATE_DISTANCE,
            ]) else {
                eprintln!("showroom practice target skipped: candidate ground unavailable");
                return Ok(Vec::new());
            };
            initial.pos[1] =
                ground + policy.body.radius + policy.body.half_height + policy.collision.skin;
            initial.rotation = [0.0, 0.0, 0.0, 1.0];
            let bounds = blueprint_collision_bounds(
                &crate::arena::instantiate_blueprint(&plan),
                initial.rotation,
            );
            let member = &room.members[&owner];
            let occupied = [MovingTankBody {
                position: member.snapshot.pos,
                bounds: blueprint_collision_bounds(&member.plan, member.snapshot.rotation),
            }];
            let Some(pose) = crate::arena::choose_hunt_spawn(
                Some(geometry),
                initial,
                bounds,
                &occupied,
                &[[0.0, 0.0, PRIVATE_DISTANCE]],
                0,
                BotGeometryBody {
                    capsule: policy.body,
                    motion: policy.collision,
                },
            ) else {
                eprintln!("showroom practice target skipped: scene placement rejected");
                return Ok(Vec::new());
            };
            let Some(block) = member.plan.plan.iter().find(|block| block.id == source) else {
                return Ok(Vec::new());
            };
            let Ok(grid) = <[i16; 3]>::try_from(block.position.as_slice()) else {
                eprintln!("showroom practice target skipped: source block position invalid");
                return Ok(Vec::new());
            };
            let mount = crate::arena::volley::block_world_position(
                member.snapshot,
                crate::arena::combat::grid_position_key(grid),
            );
            let distance = (0..3)
                .map(|i| (pose.pos[i] - mount[i]).powi(2))
                .sum::<f32>()
                .sqrt();
            if !distance.is_finite()
                || distance >= MAX_LOCK_DISTANCE
                || geometry.line_of_sight(mount, pose.pos) != Some(true)
            {
                eprintln!("showroom practice target skipped: range or line of sight rejected");
                return Ok(Vec::new());
            }
            let slot = BotSpawnSlot {
                plan,
                pos: pose.pos,
                rotation: pose.rotation,
                entry: crate::arena_bots::BotRobotEntry {
                    type_id: TARGET_TEMPLATE,
                    npc_id: 0,
                    team_id: 0,
                    col_id: 1024,
                    enable_master: 1,
                    enable_team: 0,
                },
            };
            let (guid, created) = room
                .bots
                .add_fixed_practice_target(&slot, catalog, &policy)
                .map_err(|error| {
                    eprintln!("showroom practice target creation failed: {error}");
                    IdentityError::Protocol
                })?;
            room.cluster_showroom_target = Some(PracticeTarget {
                owner,
                source,
                guid,
            });
            frames = created;
            frames.extend(room.bots.initial_physics_frames_for(&[guid]));
        }
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| member.entered && Some(**ticket) != local)
            .map(|(ticket, _)| *ticket)
            .collect();
        for recipient in recipients {
            if !frames.is_empty() {
                self.deliver(recipient, frames.clone())?;
            }
        }
        Ok(if local.is_some() { frames } else { Vec::new() })
    }

    pub(super) fn tick_cluster_showroom_target_cleanup(&mut self) -> Result<(), IdentityError> {
        let stale: Vec<_> = self
            .rooms
            .ids()
            .into_iter()
            .filter(|room_id| {
                self.rooms.get(*room_id).is_some_and(|room| {
                    room.cluster_showroom_target
                        .is_some_and(|target| !still_valid(room, &self.config.combat, target))
                })
            })
            .collect();
        for room_id in stale {
            self.reconcile_cluster_showroom_target(room_id, None)?;
        }
        Ok(())
    }
}
