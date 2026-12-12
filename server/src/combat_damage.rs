//! Target-class routing for one landed combat hit.
//!
//! The recovered tables separate four destinations: the ordinary `7020`
//! shield pool spends an absolute `attr_subshield_*` value, `3307010` and
//! `3307011` are the ultimate-shield switches and spend energy rather than
//! block HP, core blocks use `damage_vs_core`, and every other block spends
//! the caller's module HP.
//!
//! Missing shield damage stays unresolved. No recovered row states that a
//! shield hit should fall back to block HP, so applying `hp_damage` there
//! would silently invent a different target class.

use crate::arena::combat::{CombatCatalog, is_core, is_shield_block, is_ult_shield_block};

/// Damage destination for one landed hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum DamageRoute {
    /// Spend HP on a block; `versus_core` selects the recovered core column.
    Hull { damage: u16, versus_core: bool },
    /// Spend the ordinary shield pool by the absolute recovered value.
    OrdinaryShield { shield_damage: u16 },
    /// The ultimate-shield switch owns its energy cost and takes no HP here.
    UltimateShield,
    /// The target is an ordinary shield, but the weapon names no shield value.
    /// Callers must keep the hit unresolved rather than apply hull damage.
    UnresolvedShieldDamage,
}

/// Route one hit without mutating any combat state.
///
/// The class checks run before the hull branch, so an ordinary shield or an
/// ultimate shield can never be reported as `Hull`.
#[must_use]
pub fn route_damage(
    block_type: u32,
    weapon_type: u32,
    hp_damage: u16,
    catalog: &CombatCatalog,
) -> DamageRoute {
    if is_ult_shield_block(block_type) {
        return DamageRoute::UltimateShield;
    }
    if is_shield_block(block_type) {
        if crate::combat_shield::ordinary_shield_capacity(block_type).is_none() {
            return DamageRoute::UnresolvedShieldDamage;
        }
        let shield_damage = catalog.shield_damage(weapon_type).or_else(|| {
            catalog
                .weapon_damage(weapon_type)
                .and_then(|damage| damage.damage_vs_shield)
        });
        return match shield_damage {
            Some(shield_damage) => DamageRoute::OrdinaryShield { shield_damage },
            None => DamageRoute::UnresolvedShieldDamage,
        };
    }

    let versus_core = is_core(block_type);
    let damage = if versus_core {
        catalog
            .weapon_damage(weapon_type)
            .map_or(hp_damage, |damage| damage.damage_vs_core)
    } else {
        hp_damage
    };
    DamageRoute::Hull {
        damage,
        versus_core,
    }
}

/// Route one hit from its native action id, preserving charged shield tiers.
#[must_use]
pub fn route_damage_for_action(
    block_type: u32,
    action_type: &[u8],
    hp_damage: u16,
    catalog: &CombatCatalog,
) -> DamageRoute {
    if is_ult_shield_block(block_type) {
        return DamageRoute::UltimateShield;
    }
    if is_shield_block(block_type) {
        if crate::combat_shield::ordinary_shield_capacity(block_type).is_none() {
            return DamageRoute::UnresolvedShieldDamage;
        }
        let shield_damage = catalog
            .shield_damage_for_action(action_type)
            .or_else(|| {
                CombatCatalog::damage_weapon_type(action_type).and_then(|weapon_type| {
                    catalog
                        .weapon_damage(weapon_type)
                        .and_then(|damage| damage.damage_vs_shield)
                })
            });
        return match shield_damage {
            Some(shield_damage) => DamageRoute::OrdinaryShield { shield_damage },
            None => DamageRoute::UnresolvedShieldDamage,
        };
    }
    let versus_core = is_core(block_type);
    let damage = if versus_core {
        CombatCatalog::damage_weapon_type(action_type)
            .and_then(|weapon_type| catalog.weapon_damage(weapon_type))
            .map_or(hp_damage, |damage| damage.damage_vs_core)
    } else {
        hp_damage
    };
    DamageRoute::Hull {
        damage,
        versus_core,
    }
}
