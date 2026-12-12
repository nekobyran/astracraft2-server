use super::BOT_ACCOUNT_123_BLUEPRINT_ID;
use crate::arena::combat::{CombatCatalog, EquipmentControl, EquippedWeapon};
use crate::arena_bots::BotWeaponSpec;
use crate::trial_messages::{BlueprintData, StaticBlueprintBlock, StaticBlueprintData};

/// Recovered `tank.DATA[90014]` layout, re-encoded as a mode-4 static
/// blueprint. The core and attachment cells are the original catalog values;
/// only the blueprint id/name are private-server identity.
const BOT_GRENADE_LAYOUT: &[(u32, u8, [i16; 3])] = &[
    (1001, 0, [0, 0, 0]),
    (2010, 0, [-1, 0, 0]),
    (2010, 0, [1, 0, 0]),
    (2010, 0, [-2, 0, 0]),
    (2010, 0, [0, 0, 1]),
    (2010, 0, [-1, 0, 1]),
    (10010, 0, [-2, -1, -1]),
    (3100, 3, [1, -1, 0]),
    (3100, 3, [-2, -1, 0]),
    (4100, 12, [1, -1, 2]),
    (4100, 8, [-2, 0, 2]),
    (7020, 1, [2, -1, 0]),
    (7020, 3, [-3, -1, 0]),
    (7020, 0, [0, -1, 2]),
    (10010, 0, [0, -1, -1]),
    (7020, 0, [-1, -1, 2]),
    (4100, 0, [1, 1, 1]),
    (2013010, 0, [-2, 1, 0]),
    (10010, 0, [2, -1, -1]),
];

pub fn bot_grenade_blueprint() -> StaticBlueprintData {
    StaticBlueprintData {
        id: BOT_ACCOUNT_123_BLUEPRINT_ID,
        name: b"probe-grenade".to_vec(),
        painting_plans: Vec::new(),
        plan: BOT_GRENADE_LAYOUT
            .iter()
            .map(|&(block_type, rotation, position)| StaticBlueprintBlock {
                block_type,
                rotation,
                position: position.to_vec(),
            })
            .collect(),
        skill_plan: Vec::new(),
        skin_plans: Vec::new(),
        decal_plans: Vec::new(),
        trumpet_plans: Vec::new(),
    }
}

/// Build the usable weapon roster from this slot's final instantiated plan.
/// Configured specs keep their recovered range/cooldown; attack blocks missing
/// from the shared policy are resolved from the same catalog instead of being
/// silently dropped in modes whose slot plan differs from the template.
pub(super) fn final_plan_weapons(
    plan: &BlueprintData,
    configured: &[BotWeaponSpec],
    catalog: &CombatCatalog,
    preferred_distance: f32,
) -> Vec<BotWeaponSpec> {
    let garage = crate::blueprints::garage_mode(plan.id);
    let mut weapons = Vec::new();
    for block in &plan.plan {
        if crate::arena::combat::is_core(block.block_type)
            || weapons
                .iter()
                .any(|weapon: &BotWeaponSpec| weapon.block_type == block.block_type)
        {
            continue;
        }
        let Some(weapon) = catalog.weapon(garage, block, EquipmentControl::AutonomousRobot) else {
            continue;
        };
        if weapon.config.weapon_component.as_deref() == Some("weapon_jet") {
            continue;
        }
        let emitter = catalog.attack_emitter(&weapon.config);
        if emitter.is_none()
            && !weapon.config.is_direct_attack()
            && !weapon.config.is_melee_attack()
        {
            continue;
        }
        if let Some(weapon) = configured
            .iter()
            .find(|weapon| weapon.block_type == block.block_type)
        {
            weapons.push(*weapon);
            continue;
        }
        weapons.push(bot_weapon_spec(
            block.block_type,
            &weapon,
            catalog,
            preferred_distance,
        ));
    }
    weapons
}

/// Apply the shared private-server acquisition policy to one resolved weapon.
pub(crate) fn bot_weapon_spec(
    block_type: u32,
    weapon: &EquippedWeapon,
    catalog: &CombatCatalog,
    preferred_distance: f32,
) -> BotWeaponSpec {
    let range = weapon
        .config
        .max_distance
        .or_else(|| {
            catalog
                .emitter_profile(&weapon.config)
                .and_then(|profile| profile.max_range)
        })
        .unwrap_or(preferred_distance);
    let (range, cooldown_seconds) = if block_type == 4020
        && weapon.weapon_type_id == 1004020
        && weapon.config.weapon_component.as_deref() == Some("weapon_auto_shoot")
    {
        // Existing 4020 acquisition policy and AUTO_GUN_SHOOT_INTERVAL.
        (350.0, Some(0.5))
    } else if crate::arena_bot_skill_emitters::classify(block_type, weapon).is_some() {
        (range, weapon.config.cd.or_else(|| weapon.config.fire_cadence()))
    } else {
        (range, weapon.config.cd)
    };
    BotWeaponSpec {
        block_type,
        range,
        cooldown_seconds,
    }
}
