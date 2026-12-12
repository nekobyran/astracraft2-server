//! Native emitter and indicator identities for a placed mine.

use std::time::Instant;

use super::{CombatCatalog, CombatHit, CombatRequest, EquippedWeapon, skill_emitter::SkillEmitter};
use crate::arena::{ArenaMember, ArenaRoom};
use crate::arena_infinite::{ArenaFrame, ArenaPhase};
use crate::arena_messages::{self, EmitterDestroyReason};
use crate::arena_mine_lifecycle::{MineEnd, MineEndReason, MineLanding, MineTarget, RoomMines};
use crate::arena_mine_placement::{MinePlacement, MinePlacementError};
use crate::munitions::{self, MunitionOrigin, MunitionWireError};
use crate::trial_messages::BlueprintBlock;
use crate::{fields, wire};

#[derive(Default)]
pub(crate) struct RoomMinelayers {
    pub(crate) flight: Vec<MineProjectile>,
    pub(crate) landed: RoomMines,
}

pub(crate) struct MineProjectile {
    pub(crate) emitter: SkillEmitter,
    pub(crate) placement: MinePlacement,
    pub(crate) last_tick: Instant,
}

impl MineProjectile {
    pub(crate) fn from_emitter(
        block_type: u32,
        team: u32,
        emitter: SkillEmitter,
        now: Instant,
    ) -> Result<Self, MinePlacementError> {
        let origin = MunitionOrigin {
            owner: emitter.owner,
            team,
            weapon: u64::from(emitter.weapon_type),
            block: emitter.block,
        };
        let placement =
            MinePlacement::new(block_type, origin, emitter.pose.pos, emitter.direction)?;
        Ok(Self {
            emitter,
            placement,
            last_tick: now,
        })
    }
}

pub(crate) fn manages(weapon_type: u32) -> bool {
    matches!(weapon_type, 6010 | 6011 | 4006012 | 1006010 | 1006011)
}

pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    team: u32,
) -> Option<(MineProjectile, [Vec<u8>; 2])> {
    if weapon.config.skill_type.as_deref() != Some("skill_minelayer") {
        return None;
    }
    let (emitter, frames) = SkillEmitter::prepare(catalog, member, block, weapon, request)?;
    let projectile =
        match MineProjectile::from_emitter(block.block_type, team, emitter, Instant::now()) {
            Ok(projectile) => projectile,
            Err(error) => {
                eprintln!("minelayer {} did not launch: {error}", block.id);
                return None;
            }
        };
    Some((projectile, frames))
}

fn with_guid(id: u16, guid: u64) -> Vec<u8> {
    let mut out = wire::encode_message_id(id).expect("fixed minelayer message id");
    out.extend(fields::encode_u64(guid));
    out
}

/// The physical emitter stays alive after touchdown. The indicator has its
/// own GUID and is added when the private mine arms.
pub(crate) fn armed_frames(landed: MineLanding) -> [Vec<u8>; 2] {
    let mut indicator = with_guid(347, landed.indicator_guid);
    indicator.extend(fields::encode_vector3(landed.position));
    [indicator, with_guid(350, landed.projectile_guid)]
}

pub(crate) fn end_frames(end: MineEnd) -> Result<Vec<Vec<u8>>, MunitionWireError> {
    let mut frames = Vec::with_capacity(3);
    let landing = end.landing;
    let reason = if matches!(end.reason, MineEndReason::Triggered(_)) {
        frames.push(munitions::encode_mine_explode(landing.projectile_guid)?);
        EmitterDestroyReason::SelfBomb
    } else {
        EmitterDestroyReason::Removed
    };
    if end.armed {
        frames.push(with_guid(348, landing.indicator_guid));
    }
    frames.push(arena_messages::delete_emitter(
        landing.projectile_guid,
        landing.weapon_type,
        reason,
    ));
    Ok(frames)
}

pub(crate) fn trigger_effects(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    end: MineEnd,
    now: Instant,
) -> (Option<ArenaFrame>, Option<CombatHit>) {
    let MineEndReason::Triggered(target) = end.reason else {
        return (None, None);
    };
    let landing = end.landing;
    // The lower and upper measured rows use the existing damage table. For
    // the unrecovered top tier and the AI variant this private server reuses
    // the tier-two hit entry. The player stage row names only a visual action.
    let damage_row = match landing.weapon_type {
        6010 | 6011 => landing.weapon_type,
        4006012 | 1006011 => 6011,
        _ => return (None, None),
    };
    let force = catalog
        .actions
        .get(&format!("emit_{}", landing.weapon_type))
        .and_then(|row| row.get("destroy_actions"))
        .and_then(serde_json::Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .filter_map(serde_json::Value::as_str)
                .find_map(|id| {
                    let row = catalog.actions.get(id)?;
                    (row.get("template")?.as_str()? == "force")
                        .then(|| row.get("value")?.as_f64().map(|value| value as f32))
                        .flatten()
                })
        });
    let (guid, block_hash, snapshot, ticket) = match target {
        MineTarget::Player { guid, block_hash } => {
            let Some((ticket, member)) = room
                .members
                .iter()
                .find(|(_, m)| m.player.id.get() as u64 == guid)
            else {
                return (None, None);
            };
            (guid, block_hash, member.snapshot, Some(*ticket))
        }
        MineTarget::Robot { guid, block_hash } => {
            let Some(bot) = room.bots.actor(guid) else {
                return (None, None);
            };
            (guid, block_hash, bot.snapshot(), None)
        }
    };
    let impulse = force.and_then(|strength| {
        // No native direction sample survives. Use one target-only outward
        // push from the actual landing point for the private-server effect.
        let toward: [f32; 3] =
            std::array::from_fn(|axis| snapshot.pos[axis] - landing.position[axis]);
        let length = toward.iter().map(|value| value * value).sum::<f32>().sqrt();
        let world = if length > f32::EPSILON {
            toward.map(|value| value / length * strength)
        } else {
            [0.0, strength, 0.0]
        };
        if ticket.is_none() {
            room.bots.queue_magnet_force(guid, world);
            return None;
        }
        let Some(local) = crate::munitions_scene::vehicle_local_vector(snapshot.rotation, world)
        else {
            eprintln!(
                "mine {} skipped target {guid} force with invalid pose",
                landing.projectile_guid
            );
            return None;
        };
        let id = room.next_force_id;
        let Some(next) = id.checked_add(1) else {
            eprintln!(
                "mine {} could not reserve a force ID",
                landing.projectile_guid
            );
            return None;
        };
        room.next_force_id = next;
        Some(ArenaFrame {
            to: Some(guid),
            body: arena_messages::add_server_continuous_force(id, local, [0.0; 3], 0, 1),
        })
    });
    let hit = catalog.weapon_damage(damage_row).and_then(|profile| {
        let block_type = if let Some(ticket) = ticket {
            room.members
                .get(&ticket)?
                .health
                .get(&block_hash)?
                .block_type
        } else {
            room.bots.health(guid)?.get(&block_hash)?.block_type
        };
        let damage = if super::is_core(block_type) {
            profile.damage_vs_core
        } else {
            profile.damage_vs_module
        };
        let action = format!("damage_{damage_row}");
        let break_core = !room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == ArenaPhase::Running);
        let outcome = if let Some(ticket) = ticket {
            room.resolve_member_hit(
                ticket,
                block_hash,
                damage,
                action.as_bytes(),
                landing.owner,
                landing.position,
                break_core,
                catalog,
            )
        } else {
            room.resolve_bot_hit_from(
                landing.owner,
                guid,
                block_hash,
                damage,
                action.as_bytes(),
                break_core,
                catalog,
            )
        }?;
        room.reveal_after_damage_at(guid, now);
        Some(CombatHit {
            outcome,
            attacker: landing.owner,
            weapon_type: landing.weapon_type,
        })
    });
    (impulse, hit)
}
