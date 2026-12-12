//! Launch a room-owned native emitter from an equipped player's synced barrel.

use super::{CombatCatalog, CombatRequest, EquippedWeapon, grid_position_key};
use crate::arena::{ArenaMember, volley};
use crate::arena_messages::{self, EmitterCreate};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::BlueprintBlock;

pub(crate) fn manages(weapon_type: u32) -> bool {
    super::quantum::manages(weapon_type)
        || super::shock::manages(weapon_type)
        || super::mines::manages(weapon_type)
        || super::emp_trap::manages(weapon_type, weapon_type)
        || super::bombardment::manages(weapon_type, weapon_type)
        || crate::identity::identity_guide_3604010::manages(weapon_type, weapon_type)
        || crate::identity::identity_cluster_tracker::manages(weapon_type, weapon_type)
        || weapon_type == crate::arena_cluster_tracker::VARIANT_SKILL
        || crate::identity::identity_flash::manages(weapon_type)
        || crate::identity_detector_flight::manages(weapon_type)
        || crate::arena_remote_bomb::manages(weapon_type)
}

pub(crate) struct SkillEmitter {
    pub(crate) guid: u64,
    pub(crate) owner: u64,
    pub(crate) block: u64,
    pub(crate) weapon_type: u32,
    pub(crate) skin: u32,
    pub(crate) direction: [f32; 3],
    pub(crate) pose: ClientSnapshot,
}

impl SkillEmitter {
    /// Use exactly the same physical mount and direction checks for launch
    /// selection and for the eventual emitter. No entity is created here.
    pub(crate) fn barrel_pose(
        member: &ArenaMember,
        block: &BlueprintBlock,
        index: usize,
    ) -> Option<([f32; 3], [f32; 3])> {
        let barrel = member.barrels.get(&block.id)?;
        let origin = *barrel.positions.get(index)?;
        let raw = *barrel.directions.get(index)?;
        let offset = grid_position_key(<[i16; 3]>::try_from(block.position.as_slice()).ok()?);
        let mount = volley::block_world_position(member.snapshot, offset);
        let muzzle_offset_sq = (0..3)
            .map(|axis| (origin[axis] - mount[axis]).powi(2))
            .sum::<f32>();
        let norm = raw.iter().map(|value| value * value).sum::<f32>().sqrt();
        // The private tolerance permits socket and pose differences while
        // keeping the reported muzzle on the equipped vehicle.
        if !muzzle_offset_sq.is_finite()
            || muzzle_offset_sq > 50.0_f32.powi(2)
            || !norm.is_finite()
            || norm < 1e-4
        {
            return None;
        }
        Some((origin, raw.map(|value| value / norm)))
    }

    pub(crate) fn prepare(
        catalog: &CombatCatalog,
        member: &ArenaMember,
        block: &BlueprintBlock,
        weapon: &EquippedWeapon,
        request: &CombatRequest,
    ) -> Option<(Self, [Vec<u8>; 2])> {
        Self::prepare_with_speed(
            catalog,
            member,
            block,
            weapon,
            request,
            weapon.config.muzzle_velocity?,
        )
    }

    pub(crate) fn prepare_with_speed(
        catalog: &CombatCatalog,
        member: &ArenaMember,
        block: &BlueprintBlock,
        weapon: &EquippedWeapon,
        request: &CombatRequest,
        speed: f32,
    ) -> Option<(Self, [Vec<u8>; 2])> {
        let action_id = catalog.emitter_action_id_for(&weapon.config)?;
        Self::prepare_with_action(catalog, member, block, weapon, request, speed, action_id)
    }

    /// Explicit action selection preserves the physical and weapon identifiers.
    /// Callers must document any compatibility action chosen for another row.
    pub(crate) fn prepare_with_action(
        catalog: &CombatCatalog,
        member: &ArenaMember,
        block: &BlueprintBlock,
        weapon: &EquippedWeapon,
        request: &CombatRequest,
        speed: f32,
        action_id: &str,
    ) -> Option<(Self, [Vec<u8>; 2])> {
        let barrel = member.barrels.get(&block.id)?;
        let index = usize::try_from(barrel.selected).ok()?;
        Self::prepare_from_barrel(catalog, member, block, weapon, request, (action_id, speed), index)
    }

    pub(crate) fn prepare_from_barrel(
        catalog: &CombatCatalog,
        member: &ArenaMember,
        block: &BlueprintBlock,
        weapon: &EquippedWeapon,
        request: &CombatRequest,
        (action_id, speed): (&str, f32),
        index: usize,
    ) -> Option<(Self, [Vec<u8>; 2])> {
        if !speed.is_finite() || speed <= 0.0 {
            return None;
        }
        let CombatRequest::Skill { extra_kwargs, .. } = request else {
            return None;
        };
        let action = catalog.actions.get(action_id)?;
        if action.get("template")?.as_str()? != "emit"
            || action.get("client_perform")?.as_u64()? != 0
        {
            return None;
        }
        let (origin, direction) = Self::barrel_pose(member, block, index)?;
        let owner = member.player.id.get() as u64;
        let guid = crate::world::next_entity_guid();
        let skin = crate::arena_skills::block_skin_type(&member.plan, block.id);
        let pose = ClientSnapshot {
            frame_cnt: member.snapshot.frame_cnt,
            pos: origin,
            rotation: volley::player_emitter_rotation(direction),
            velocity: direction.map(|value| value * speed),
            angular_velocity: [0.0; 3],
            grounded: 0,
            in_contact: 0,
        };
        let extra = volley::player_emitter_extra(
            extra_kwargs
                .get("button_aggregate")
                .and_then(serde_json::Value::as_bool),
        );
        let create = arena_messages::create_emitter(&EmitterCreate {
            guid,
            owner_id: owner,
            weapon_id: block.id,
            weapon_type: weapon.weapon_type_id,
            skin_type: skin,
            action_type_id: action_id.as_bytes(),
            combat_type: -1,
            pos: pose.pos,
            rot: pose.rotation,
            extra_args: &extra,
        })
        .ok()?;
        Some((
            Self {
                guid,
                owner,
                block: block.id,
                weapon_type: weapon.weapon_type_id,
                skin,
                direction,
                pose,
            },
            [create, arena_messages::physics_full(guid, &pose)],
        ))
    }
}
