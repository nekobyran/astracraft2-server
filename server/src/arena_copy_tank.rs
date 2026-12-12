//! Domain rules for the temporary 3111060 vehicle.
//!
//! The 3111060 30-second buff and both per-second energy rates come from the
//! recovered tables. Reusing that buff and duration for 3111061 is a private
//! compatibility choice, not a measured original duration. The health and
//! shield accounting are also private-server policy.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::arena::combat::{self, BlockHealth, CombatCatalog};
use crate::combat_shield::OrdinaryShieldLedger;
use crate::trial_messages::{BlueprintData, StaticBlueprintData};

pub const BLOCK_TYPE: u32 = 3_111_060;
pub const MODE_BLOCK_TYPE: u32 = 3_111_061;
pub const DURATION: Duration = Duration::from_secs(30);
pub const ENERGY_MAX: f32 = 100.0;
pub const ENERGY_PER_SECOND: f32 = 0.5;
pub const MODE_ENERGY_PER_SECOND: f32 = 50.0;
pub const LOCK_DISTANCE: f32 = 1000.0;

pub(crate) fn is_copy_block(block_type: u32) -> bool {
    matches!(block_type, BLOCK_TYPE | MODE_BLOCK_TYPE)
}

/// Use only the actual physical block and its resolved player weapon row.
/// The mode-block whitelist comes from its info_block valid-by-game-type
/// field. It does not make the hidden editor item visible or grant ownership.
pub(crate) fn player_energy_rate(
    block_type: u32,
    weapon_type: u32,
    match_type: u16,
) -> Option<f32> {
    if (block_type, weapon_type) == (BLOCK_TYPE, BLOCK_TYPE) {
        return Some(ENERGY_PER_SECOND);
    }
    if (block_type, weapon_type) != (MODE_BLOCK_TYPE, MODE_BLOCK_TYPE) {
        return None;
    }
    use crate::identity::modes::registry::ModeFamily;
    let family = crate::identity::modes::registry::get(match_type)?.family;
    matches!(
        family,
        ModeFamily::Energy
            | ModeFamily::DeathMatchStandard
            | ModeFamily::DeathMatchFierce
            | ModeFamily::SingleTrain
            | ModeFamily::PartyTest
            | ModeFamily::Football
            | ModeFamily::Train
            | ModeFamily::PartyEditor
            | ModeFamily::RunParty
            | ModeFamily::Builder
            | ModeFamily::Stage
            | ModeFamily::BlockShop
            | ModeFamily::Race
            | ModeFamily::RogueMatch
            | ModeFamily::PkBattle
    )
    .then_some(MODE_ENERGY_PER_SECOND)
}

#[derive(Clone, Debug)]
pub struct CopyEnergy {
    pub amount: f32,
    pub updated_at: Instant,
    pub per_second: f32,
}

impl CopyEnergy {
    pub fn new(now: Instant, per_second: f32) -> Self {
        Self {
            amount: 0.0,
            updated_at: now,
            per_second,
        }
    }

    pub fn advance(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated_at).as_secs_f32();
        self.amount = (self.amount + elapsed * self.per_second).min(ENERGY_MAX);
        self.updated_at = now.max(self.updated_at);
    }

    pub fn set_rate(&mut self, now: Instant, per_second: f32) {
        self.advance(now);
        self.per_second = per_second;
    }

    pub fn ready(&self) -> bool {
        self.amount >= ENERGY_MAX
    }
}

pub fn health_total(health: &BTreeMap<u32, BlockHealth>) -> (u64, u64) {
    health.values().fold((0, 0), |(hp, max), block| {
        (hp + u64::from(block.hp), max + u64::from(block.max_hp))
    })
}

pub fn has_live_core(health: &BTreeMap<u32, BlockHealth>) -> bool {
    health
        .values()
        .any(|block| combat::is_core(block.block_type) && block.hp > 0)
}

/// Keep only living target blocks and allocate fresh scene GUIDs. Button
/// positions and skin lists are kept in the target's native grid coordinates.
pub fn copy_live_plan(
    source: &BlueprintData,
    source_health: &BTreeMap<u32, BlockHealth>,
    owner_plan_id: u32,
) -> BlueprintData {
    let mut filtered = source.clone();
    retain_live_blocks(&mut filtered, source_health);
    filtered.id = owner_plan_id;
    crate::arena::instantiate_blueprint(&StaticBlueprintData::from_blueprint(&filtered))
}

/// Keep button bindings consistent with the blocks that remain in the plan.
pub fn retain_live_blocks(plan: &mut BlueprintData, health: &BTreeMap<u32, BlockHealth>) {
    let live: BTreeSet<u64> = health
        .values()
        .filter(|b| b.hp > 0)
        .map(|b| b.block_guid)
        .collect();
    plan.plan.retain(|block| live.contains(&block.id));
    let positions: BTreeSet<Vec<i16>> = plan.plan.iter().map(|b| b.position.clone()).collect();
    for button in &mut plan.skill_plan {
        button.block_positions.retain(|pos| {
            positions
                .iter()
                .any(|p| p.len() == 3 && (0..3).all(|i| f32::from(p[i]) == pos[i]))
        });
    }
    plan.skill_plan
        .retain(|button| !button.block_positions.is_empty());
}

/// Scale each new block from the caster's health fraction. Living blocks are
/// kept at one HP minimum rather than manufacturing an immediate death.
pub fn initial_copy_health(
    catalog: &CombatCatalog,
    plan: &BlueprintData,
    caster: &BTreeMap<u32, BlockHealth>,
    original_maximum: u64,
) -> Result<BTreeMap<u32, BlockHealth>, combat::CombatError> {
    let hp = health_total(caster).0.min(original_maximum);
    let mut result = catalog.initial_health(crate::blueprints::garage_mode(plan.id), plan)?;
    for block in result.values_mut() {
        block.hp = if original_maximum == 0 {
            0
        } else {
            ((u64::from(block.max_hp) * hp / original_maximum) as u16).max(1)
        };
    }
    Ok(result)
}

/// Net hull loss is measured against the temporary vehicle's initial HP.
/// Healing cannot raise any restored block above its entry HP. A living
/// temporary core must not produce a fresh, unattributed core death.
pub fn restore_health(
    original: &BTreeMap<u32, BlockHealth>,
    initial_copy_hp: u64,
    current: &BTreeMap<u32, BlockHealth>,
) -> BTreeMap<u32, BlockHealth> {
    let current_hp = health_total(current).0.min(initial_copy_hp);
    let mut restored = original.clone();
    for block in restored.values_mut() {
        let hp = if initial_copy_hp == 0 {
            0
        } else {
            u64::from(block.hp) * current_hp / initial_copy_hp
        } as u16;
        block.hp = if combat::is_core(block.block_type) && block.hp > 0 {
            hp.max(1)
        } else {
            hp
        };
    }
    restored.retain(|_, block| block.hp > 0);
    restored
}

/// Preserve the original shield budget. Copying a shield does not create a
/// free shield, and only its net loss is subtracted when returning.
pub fn copy_shields(
    original: &OrdinaryShieldLedger,
    original_health: &BTreeMap<u32, BlockHealth>,
    copied_health: &BTreeMap<u32, BlockHealth>,
) -> (OrdinaryShieldLedger, f32) {
    let mut budget: f32 = original_health
        .keys()
        .filter_map(|hash| original.get(*hash))
        .filter(|pool| pool.enabled)
        .map(|pool| pool.remaining.max(0.0))
        .sum();
    let mut copied = OrdinaryShieldLedger::default();
    copied.sync_blocks(copied_health.iter().map(|(hash, b)| (*hash, b.block_type)));
    for hash in copied_health.keys() {
        if let Some(pool) = copied.get_mut(*hash) {
            pool.remaining = budget.min(pool.max_shield);
            budget -= pool.remaining;
            pool.enabled = pool.remaining > 0.0;
        }
    }
    let initial = shield_total(&copied, copied_health);
    (copied, initial)
}

pub fn shield_total(shields: &OrdinaryShieldLedger, health: &BTreeMap<u32, BlockHealth>) -> f32 {
    health
        .keys()
        .filter_map(|hash| shields.get(*hash))
        .map(|pool| pool.remaining.max(0.0))
        .sum()
}

pub fn restore_shields(
    mut original: OrdinaryShieldLedger,
    original_health: &BTreeMap<u32, BlockHealth>,
    initial_copy: f32,
    current: &OrdinaryShieldLedger,
    current_health: &BTreeMap<u32, BlockHealth>,
) -> OrdinaryShieldLedger {
    let mut loss = (initial_copy - shield_total(current, current_health)).max(0.0);
    for hash in original_health.keys() {
        if let Some(pool) = original.get_mut(*hash) {
            let spent = loss.min(pool.remaining);
            pool.remaining -= spent;
            loss -= spent;
        }
    }
    original.sync_blocks(
        original_health
            .iter()
            .map(|(hash, b)| (*hash, b.block_type)),
    );
    original
}
