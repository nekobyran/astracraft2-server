//! Private-server launch preparation for the two native bomb-plane weapons.
//!
//! The client creates the plane and supplies its two sockets through 3040.
//! The action row proves the client-side raycast effect, not a firing cadence
//! or the units of the recovered flight speed and distance. This module does
//! not schedule shots or create a second plane entity.

use super::raycast::{pack, session, vector};
use super::{ActionRecord, BarrelSnapshot, CombatCatalog, EquipmentControl, grid_position_key};
use crate::arena::{ArenaMember, Participation};

/// Extra room around the private hover estimate for the animated sockets.
/// The original hover calculation references BLOCK_SIZE but its operator is
/// not mapped, so this is a private limit rather than an original measurement.
const SOCKET_MARGIN_CELLS: f32 = 10.0;

pub(crate) struct PlaneShot {
    pub frame: Vec<u8>,
    pub muzzle: [f32; 3],
    pub direction: [f32; 3],
    /// Unscaled `raycast_emit.muzzle_velocity` from the recovered row.
    pub muzzle_speed: f32,
    /// Unscaled `raycast_emit.distance` from the recovered row.
    pub max_distance: f32,
    pub barrel_index: u8,
    pub weapon_type: u32,
}

fn within(a: [f32; 3], b: [f32; 3], radius: f32) -> bool {
    a.into_iter()
        .zip(b)
        .map(|(a, b)| (f64::from(a) - f64::from(b)).powi(2))
        .sum::<f64>()
        <= f64::from(radius).powi(2)
}

/// Caller must invoke this only for an accepted, still-active skill window.
/// `plane_pos` is the latest validated 3048 position for that same window.
/// Both shots require current 3040 sockets; no pose is invented if absent.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block_guid: u64,
    plane_pos: Option<[f32; 3]>,
) -> Option<[PlaneShot; 2]> {
    if !member.entered || member.dismantled || member.participation != Participation::Combat {
        return None;
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid)?;
    let weapon = catalog.weapon(
        crate::blueprints::garage_mode(member.plan.id),
        block,
        EquipmentControl::Player,
    )?;
    if !matches!(
        (block.block_type, weapon.weapon_type_id),
        (1_204_070, 1_204_070) | (2_013_030, 2_013_030)
    ) || weapon.config.component() != Some("skill_bomb_plane")
        || weapon.config.weapon_component.as_deref() != Some("weapon_bomb_plane")
    {
        return None;
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = grid_position_key(grid);
    let health = member.health.get(&hash)?;
    if health.block_guid != block_guid || health.hp == 0 {
        return None;
    }
    let block_pos = crate::arena::volley::block_world_position(member.snapshot, hash);
    let hover = weapon.config.hover_height?;
    if !hover.is_finite() || hover < 0.0 || !block_pos.iter().all(|value| value.is_finite()) {
        return None;
    }
    let margin = SOCKET_MARGIN_CELLS * crate::arena::volley::BLOCK_SIZE;
    let bound = hover * crate::arena::volley::BLOCK_SIZE + margin;
    if let Some(plane) = plane_pos
        && (!plane.iter().all(|value| value.is_finite()) || !within(plane, block_pos, bound))
    {
        return None;
    }
    let barrel: &BarrelSnapshot = member.barrels.get(&block_guid)?;
    if !matches!(barrel.selected, -1 | 0 | 1)
        || barrel.positions.len() != 2
        || barrel.directions.len() != 2
    {
        return None;
    }
    let action_name = format!("raycast_emit_{}", weapon.weapon_type_id);
    let action = catalog.actions.get(&action_name)?;
    if action.get("template")?.as_str() != Some("raycast_emit")
        || action.get("client_perform")?.as_u64() != Some(1)
        || action.get("do_fly_simulate")?.as_u64() != Some(1)
        || action.get("use_server_rot_pos")?.as_u64() != Some(1)
    {
        return None;
    }
    let speed = action.get("muzzle_velocity")?.as_f64()? as f32;
    let distance = action.get("distance")?.as_f64()? as f32;
    if !speed.is_finite() || speed <= 0.0 || !distance.is_finite() || distance <= 0.0 {
        return None;
    }
    let owner = member.player.id.get() as u64;
    let skin = crate::arena_skills::block_skin_type(&member.plan, block_guid);
    let mut shots = Vec::with_capacity(2);
    for index in 0..2 {
        let muzzle = barrel.positions[index];
        let raw = barrel.directions[index];
        let length = raw
            .iter()
            .map(|axis| f64::from(*axis).powi(2))
            .sum::<f64>()
            .sqrt();
        if !muzzle.iter().all(|value| value.is_finite())
            || !within(muzzle, block_pos, bound)
            || plane_pos.is_some_and(|plane| !within(muzzle, plane, margin))
            || !length.is_finite()
            || length <= f64::EPSILON
        {
            return None;
        }
        let direction = raw.map(|axis| (f64::from(axis) / length) as f32);
        let record = ActionRecord {
            action_type: action_name.as_bytes().to_vec(),
            attacker: owner,
            block_guid,
            emit_guid: 0,
            target: 0,
            session: session(),
            extra_args: pack(vec![
                ("barrel_idx".into(), (index as u32).into()),
                ("block_type".into(), block.block_type.into()),
                ("weapon_type".into(), weapon.weapon_type_id.into()),
                ("weapon_hash".into(), hash.into()),
                ("skin_type".into(), skin.into()),
                ("pos".into(), vector(muzzle)),
                ("weapon_pos".into(), vector(block_pos)),
                ("shoot_dir".into(), vector(direction)),
            ]),
            data: pack(vec![
                ("pos".into(), vector(muzzle)),
                ("dir".into(), vector(direction)),
                ("barrel_idx".into(), (index as u32).into()),
            ]),
        };
        shots.push(PlaneShot {
            frame: crate::arena_messages::combat_action(&record).ok()?,
            muzzle,
            direction,
            muzzle_speed: speed,
            max_distance: distance,
            barrel_index: index as u8,
            weapon_type: weapon.weapon_type_id,
        });
    }
    shots.try_into().ok()
}


