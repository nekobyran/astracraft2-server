//! Single-target private-server settlement for one 3704010 phase decision.
//!
//! The phase claim is consumed even for a miss. The caller still owns room
//! storage, action delivery, cooldown and the central hit/death tick. This
//! deliberately does not implement the railgun's unverified pass or overlap.

use super::charge_ray::{ChargeRay, ChargeRayAction, ChargeRayPhase};
use super::{CombatCatalog, CombatHit, EquipmentControl, hitscan};
use crate::arena::{ArenaRoom, Participation};

pub(crate) enum ChargeRayExecution {
    /// The room, owner, equipped block or current barrel no longer permits fire.
    InvalidEmitter { disable: Option<ChargeRayAction> },
    /// The phase action was already consumed, superseded or cancelled.
    AlreadyUsed,
    /// This stage has been consumed, including when the ray missed.
    Fired {
        session: u32,
        phase: ChargeRayPhase,
        hit: Option<CombatHit>,
    },
}

impl ChargeRayExecution {
    pub(crate) fn into_hit(self) -> Option<CombatHit> {
        match self {
            Self::Fired { hit, .. } => hit,
            Self::InvalidEmitter { .. } | Self::AlreadyUsed => None,
        }
    }
}

fn live_muzzle(
    room: &ArenaRoom,
    attacker: u64,
    block_guid: u64,
    catalog: &CombatCatalog,
) -> Option<([f32; 3], [f32; 3], f32)> {
    if room.combat_alive.get(&attacker) == Some(&false)
        || room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        || room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == crate::arena_infinite::ArenaPhase::Ended
                || rules.competitor(attacker).is_some_and(|entry| !entry.alive)
        })
    {
        return None;
    }
    let member = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == attacker)?;
    if !member.entered || member.dismantled || member.participation != Participation::Combat {
        return None;
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid && block.block_type == 3704010)?;
    if !member
        .health
        .values()
        .any(|block| block.block_guid == block_guid && block.hp > 0)
    {
        return None;
    }
    let weapon = catalog.weapon(
        crate::blueprints::garage_mode(member.plan.id),
        block,
        EquipmentControl::Player,
    )?;
    if weapon.weapon_type_id != 3704010 || weapon.config.component() != Some("skill_railgun") {
        return None;
    }
    let max_distance = weapon
        .config
        .max_distance
        .filter(|distance| distance.is_finite() && *distance > 0.0)?;
    let barrel = member.barrels.get(&block_guid)?;
    if !matches!(barrel.selected, -1 | 0) {
        return None;
    }
    let reported_position = *barrel.positions.first()?;
    let raw_direction = *barrel.directions.first()?;
    let length = raw_direction
        .iter()
        .map(|axis| f64::from(*axis).powi(2))
        .sum::<f64>()
        .sqrt();
    if !reported_position.iter().all(|axis| axis.is_finite())
        || !length.is_finite()
        || length <= f64::EPSILON
    {
        return None;
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let muzzle =
        crate::arena::volley::block_world_position(member.snapshot, super::grid_position_key(grid));
    if !muzzle.iter().all(|axis| axis.is_finite()) {
        return None;
    }
    let direction = raw_direction.map(|axis| (f64::from(axis) / length) as f32);
    Some((muzzle, direction, max_distance))
}

/// Consume and execute one phase using the existing scene/target/HP path.
/// `hp_damage` is a caller-selected private-server value, not a recovered
/// original value. The caller runs the returned hit through `room_hit_tick`.
pub(crate) fn execute(
    room: &mut ArenaRoom,
    charge: &mut ChargeRay,
    action: ChargeRayAction,
    attacker: u64,
    block_guid: u64,
    hp_damage: u16,
    catalog: &CombatCatalog,
) -> ChargeRayExecution {
    let Some(phase) = charge.claim_ray(&action) else {
        return ChargeRayExecution::AlreadyUsed;
    };
    let Some((muzzle, direction, max_distance)) = live_muzzle(room, attacker, block_guid, catalog)
    else {
        return ChargeRayExecution::InvalidEmitter {
            disable: charge.cancel(),
        };
    };
    let target = hitscan::find_target(room, attacker, muzzle, direction, max_distance);
    let hit = target.and_then(|target| {
        let block_type = room.block_type_of(target.target, target.block_hash)?;
        let is_shield =
            super::is_shield_block(block_type) || super::is_ult_shield_block(block_type);
        let damage_action = match phase {
            ChargeRayPhase::Pulse(_) => "damage_3704010_1",
            ChargeRayPhase::Final => "damage_3704010_3",
        };
        // The stage's emitter is needed to select its shield attribute. Hull
        // hits keep the damage action for the existing break/debris feedback.
        let hit_action = if is_shield {
            action.action_type
        } else {
            damage_action
        };
        let break_core = !room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Running);
        let ticket = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == target.target)
            .map(|(ticket, _)| *ticket);
        let outcome = match ticket {
            Some(ticket) => room.resolve_member_hit(
                ticket,
                target.block_hash,
                hp_damage,
                hit_action.as_bytes(),
                attacker,
                muzzle,
                break_core,
                catalog,
            ),
            None => room.resolve_bot_hit_from(
                attacker,
                target.target,
                target.block_hash,
                hp_damage,
                hit_action.as_bytes(),
                break_core,
                catalog,
            ),
        }?;
        room.reveal_after_damage(target.target);
        Some(CombatHit {
            outcome,
            attacker,
            weapon_type: 3704010,
        })
    });
    ChargeRayExecution::Fired {
        session: action.session,
        phase,
        hit,
    }
}
