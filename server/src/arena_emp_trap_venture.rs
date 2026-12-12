//! Three projectile actions belonging to physical weapon 5005010.
//!
//! The recovered skill has one barrel and names three emitter actions, but no
//! spacing, server-trailing parameters, HP damage or release force is given.
//! The private room starts all three simultaneously at the admitted barrel
//! pose and interprets the skill's muzzle velocity as scene units per second,
//! as for 3404010. A zero effect time is evaluated by the existing flight
//! window rule. No force or HP damage is inferred. Physical block 5015011 has
//! a separate melee skill and is not an alias for this weapon.

use super::*;
use crate::arena::volley;
use crate::arena_messages::EmitterCreate;

pub(crate) const WEAPON: u32 = 5_005_010;
pub(super) const SHIELD_ACTION: &[u8] = b"attr_subshield_3404010";
const ACTIONS: [&str; 3] = ["emit_5005010", "emit_5005011", "emit_5005012"];

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == WEAPON && weapon_type == WEAPON
}

/// Call after the room's equipment, ownership, ammunition and cadence checks.
/// The caller commits all three bodies only after the 1047 skill acceptance.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
    team: u32,
    now: Instant,
) -> Result<[(EmpProjectile, [Vec<u8>; 2]); 3], EmpLaunchError> {
    if !manages(block.block_type, weapon.weapon_type_id) {
        return Err(EmpLaunchError::Unsupported);
    }
    let CombatRequest::Skill {
        tank_guid,
        block_guid,
        extra_kwargs,
    } = request
    else {
        return Err(EmpLaunchError::InvalidEmitter);
    };
    if *tank_guid != member.player.id.get() as u64 || *block_guid != block.id {
        return Err(EmpLaunchError::InvalidEmitter);
    }
    let (emitter, _) = SkillEmitter::prepare(catalog, member, block, weapon, request)
        .ok_or(EmpLaunchError::InvalidEmitter)?;
    from_emitter(
        catalog,
        block.block_type,
        weapon,
        emitter,
        extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool),
        team,
        now,
    )
}

/// The bot route may reuse this only after its existing actor, block, equipped
/// weapon, target, scene and firing checks admit the source emitter.
pub(crate) fn from_emitter(
    catalog: &CombatCatalog,
    block_type: u32,
    weapon: &EquippedWeapon,
    emitter: SkillEmitter,
    button_aggregate: Option<bool>,
    team: u32,
    now: Instant,
) -> Result<[(EmpProjectile, [Vec<u8>; 2]); 3], EmpLaunchError> {
    if !manages(block_type, weapon.weapon_type_id)
        || weapon.config.skill_type.as_deref() != Some("skill_emp_trap")
        || emitter.weapon_type != weapon.weapon_type_id
        || emitter.block != weapon.block_guid
    {
        return Err(EmpLaunchError::Unsupported);
    }
    let named: Vec<_> = CombatCatalog::start_action_ids(&weapon.config)
        .into_iter()
        .filter(|id| id.starts_with("emit_"))
        .collect();
    if named.as_slice() != ACTIONS.as_slice() {
        return Err(EmpLaunchError::MissingEmitterFields);
    }
    let speed = weapon
        .config
        .muzzle_velocity
        .filter(|speed| speed.is_finite() && *speed > 0.0)
        .ok_or(EmpLaunchError::MissingEmitterFields)?;
    let profiles = catalog.emitter_profiles(&weapon.config);
    if profiles.len() != ACTIONS.len() {
        return Err(EmpLaunchError::MissingEmitterFields);
    }
    let extra = volley::player_emitter_extra(button_aggregate);
    let mut projectiles = Vec::with_capacity(ACTIONS.len());
    for (index, (action_id, profile)) in ACTIONS.iter().zip(profiles).enumerate() {
        let action = catalog
            .actions
            .get(*action_id)
            .ok_or(EmpLaunchError::MissingEmitterFields)?;
        if action.get("template").and_then(serde_json::Value::as_str) != Some("emit")
            || action
                .get("client_perform")
                .and_then(serde_json::Value::as_u64)
                != Some(0)
            || profile.geom_type != Some(0)
        {
            return Err(EmpLaunchError::MissingEmitterFields);
        }
        let radius = profile
            .blast_radius
            .filter(|radius| radius.is_finite() && *radius > 0.0)
            .ok_or(EmpLaunchError::MissingEmitterFields)?;
        let lifetime = profile
            .lifetime
            .filter(|lifetime| lifetime.is_finite() && *lifetime > 0.0)
            .ok_or(EmpLaunchError::MissingEmitterFields)?;
        let max_range = profile
            .max_range
            .or(weapon.config.max_distance)
            .filter(|range| range.is_finite() && *range > 0.0)
            .ok_or(EmpLaunchError::MissingEmitterFields)?;
        let effect_time = action
            .get("effect_time")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or(EmpLaunchError::MissingEmitterFields)?;
        let guid = if index == 0 {
            emitter.guid
        } else {
            crate::world::next_entity_guid()
        };
        let pose = emitter.pose;
        let body = SkillEmitter {
            guid,
            owner: emitter.owner,
            block: emitter.block,
            weapon_type: emitter.weapon_type,
            skin: emitter.skin,
            direction: emitter.direction,
            pose,
        };
        let create = arena_messages::create_emitter(&EmitterCreate {
            guid,
            owner_id: body.owner,
            weapon_id: body.block,
            weapon_type: body.weapon_type,
            skin_type: body.skin,
            action_type_id: action_id.as_bytes(),
            combat_type: -1,
            pos: pose.pos,
            rot: pose.rotation,
            extra_args: &extra,
        })
        .map_err(|_| EmpLaunchError::InvalidEmitter)?;
        let mut engine = MunitionEngine::new(crate::arena::BOT_TICK_SECONDS)?;
        let (id, _) = engine.fire(
            MunitionOrigin {
                owner: body.owner,
                team,
                weapon: u64::from(body.weapon_type),
                block: body.block,
            },
            MunitionSpec {
                kind: MunitionKind::LineProjectile,
                speed,
                max_range,
                friendly_fire: true,
                ..MunitionSpec::NONE
            },
            pose.pos,
            body.direction,
            None,
        )?;
        projectiles.push((
            EmpProjectile {
                emitter: body,
                engine,
                id,
                origin: pose.pos,
                speed,
                radius,
                force: 0.0,
                effect_time,
                remaining: Duration::from_secs_f32(lifetime),
                last_tick: now,
                finished: false,
            },
            [create, arena_messages::physics_full(guid, &pose)],
        ));
    }
    projectiles
        .try_into()
        .map_err(|_| EmpLaunchError::MissingEmitterFields)
}


