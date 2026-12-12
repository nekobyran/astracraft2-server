//! Admission and delivery for 3111050's carried repair kit.
//!
//! `info_skill[3111050].cd_2` is the second-phase cooldown. The recovered
//! `info_lock_task[3111050]` requires one teammate within 500 units. The source
//! and target tank positions, three-dimensional distance and per-installed-
//! block cooldown are private-server interpretations of those fields.
//!
//! This module does not infer `heal_3111050` values or an emitter flight. It
//! starts the existing private repair-kit channel, which has its own full
//! restoration rule. The first-phase 175-unit pickup remains in the existing
//! instrument path and is not claimed as the original overlap radius.

use std::time::{Duration, Instant};

use super::modes::{self, ModeMatch};
use crate::arena::combat::{CombatCatalog, EquipmentControl, SkillConfig};
use crate::arena::{ArenaRoom, MemberId, Participation};

pub(super) const BLOCK_TYPE: u32 = 3_111_050;
const LOCK_DISTANCE: f64 = 500.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reject {
    InvalidOwner,
    InvalidBlock,
    InvalidPhase,
    InvalidTarget,
    NotTeammates,
    TargetOutOfRange,
    RepairUnavailable,
    Cooldown,
    InvalidCooldown,
    MissingSkillState,
}

pub(super) enum PreparedPhase {
    /// The caller must keep the existing instrument pickup path for this case.
    Pickup,
    /// Deliver only after the same 3041 is admitted by the ordinary skill path.
    Delivery(PreparedDelivery),
}

pub(super) struct PreparedDelivery {
    ticket: MemberId,
    owner: u64,
    block: u64,
    target: u64,
    kit: u64,
    cooldown_config: SkillConfig,
    cooldown_seconds: f32,
}

pub(super) struct DeliveryFrames {
    /// Sent only to the owner of the 3111050 block.
    pub(super) owner_only: Vec<Vec<u8>>,
    /// Sent to every entered participant, including the owner.
    pub(super) room: Vec<Vec<u8>>,
}

fn requested_target(extra: &serde_json::Value) -> Result<Option<u64>, Reject> {
    let Some(value) = extra.get("target_list") else {
        return Ok(None);
    };
    let items = value.as_array().ok_or(Reject::InvalidTarget)?;
    match items.as_slice() {
        [] => Ok(None),
        [target] => target
            .as_u64()
            .filter(|guid| *guid != 0)
            .map(Some)
            .ok_or(Reject::InvalidTarget),
        _ => Err(Reject::InvalidTarget),
    }
}

fn target_position(
    room: &ArenaRoom,
    guid: u64,
    online: &impl Fn(MemberId) -> bool,
) -> Option<[f32; 3]> {
    if room.combat_alive.get(&guid) == Some(&false) {
        return None;
    }
    if let Some((&ticket, member)) = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == guid)
    {
        return (online(ticket)
            && member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
            && member.health.values().any(|block| block.hp > 0))
        .then_some(member.snapshot.pos);
    }
    let actor = room.bots.actor(guid)?;
    (actor.is_alive()
        && room
            .bots
            .health(guid)
            .is_some_and(|health| health.values().any(|block| block.hp > 0)))
    .then_some(actor.snapshot().pos)
}

/// Validate before the generic 3041 path sends success or changes skill state.
///
/// The caller supplies the current authoritative mode and an online-session
/// predicate for other human players. No target, no team and team zero are not
/// evidence of a teammate. The existing pickup path remains responsible for
/// locating and consuming a map kit.
pub(super) fn prepare(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    mode: Option<&ModeMatch>,
    ticket: MemberId,
    block_guid: u64,
    extra: &serde_json::Value,
    now: Instant,
    wall_seconds: f64,
    online: impl Fn(MemberId) -> bool,
) -> Result<PreparedPhase, Reject> {
    if !wall_seconds.is_finite() {
        return Err(Reject::InvalidOwner);
    }
    let member = room.members.get(&ticket).ok_or(Reject::InvalidOwner)?;
    let owner = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || room.combat_alive.get(&owner) == Some(&false)
        || !member.health.values().any(|block| block.hp > 0)
    {
        return Err(Reject::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid && block.block_type == BLOCK_TYPE)
        .ok_or(Reject::InvalidBlock)?;
    if !member
        .health
        .values()
        .any(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(Reject::InvalidBlock);
    }
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .filter(|weapon| {
            weapon.weapon_type_id == BLOCK_TYPE
                && weapon.config.skill_type.as_deref() == Some("skill_data_storage")
        })
        .ok_or(Reject::InvalidBlock)?;
    if member
        .skills
        .get(&block_guid)
        .is_some_and(|state| state.in_cooldown(now))
    {
        return Err(Reject::Cooldown);
    }

    let target = requested_target(extra)?;
    let Some(kit) = member.carried_repair_kit else {
        return if target.is_none() {
            Ok(PreparedPhase::Pickup)
        } else {
            Err(Reject::InvalidPhase)
        };
    };
    let target = target.ok_or(Reject::InvalidPhase)?;
    if target == owner {
        return Err(Reject::InvalidTarget);
    }
    if !matches!(
        modes::registry::get(room.match_type()).map(|rule| rule.team),
        Some(modes::registry::TeamRule::Fixed { .. })
    ) {
        return Err(Reject::NotTeammates);
    }
    let mode = mode
        .filter(|mode| !mode.is_ended())
        .ok_or(Reject::NotTeammates)?;
    let team = mode
        .participant_team(owner)
        .filter(|team| *team != 0)
        .ok_or(Reject::NotTeammates)?;
    if mode.participant_team(target) != Some(team) {
        return Err(Reject::NotTeammates);
    }
    if mode.participant_alive(owner) != Some(true) || mode.participant_alive(target) != Some(true) {
        return Err(Reject::InvalidTarget);
    }
    let target_pos = target_position(room, target, &online).ok_or(Reject::InvalidTarget)?;
    let owner_pos = member.snapshot.pos;
    if !owner_pos
        .iter()
        .chain(target_pos.iter())
        .all(|axis| axis.is_finite())
    {
        return Err(Reject::InvalidTarget);
    }
    let distance_sq: f64 = owner_pos
        .iter()
        .zip(target_pos)
        .map(|(left, right)| (f64::from(*left) - f64::from(right)).powi(2))
        .sum();
    if distance_sq > LOCK_DISTANCE.powi(2) {
        return Err(Reject::TargetOutOfRange);
    }
    if room.repair_blocked(target, wall_seconds) || room.repairs.contains_key(&target) {
        return Err(Reject::RepairUnavailable);
    }
    let cooldown = weapon
        .config
        .cd_2
        .filter(|cd| cd.is_finite() && *cd > 0.0 && Duration::try_from_secs_f32(*cd).is_ok())
        .ok_or(Reject::InvalidCooldown)?;
    // The generic path already called `SkillState::start` for this press.
    // 3111050 has no fuel, ammunition, normal cd or firing cadence. Refuse a
    // changed catalog rather than spending a second resource when setting cd_2.
    if weapon.config.cd.is_some()
        || weapon.config.delay_cd != 0
        || weapon.config.fuel().is_some()
        || weapon.config.ammunition_amount.is_some()
        || weapon.config.fire_cadence().is_some()
    {
        return Err(Reject::InvalidCooldown);
    }
    let mut cooldown_config = weapon.config;
    cooldown_config.cd = Some(cooldown);
    Ok(PreparedPhase::Delivery(PreparedDelivery {
        ticket,
        owner,
        block: block_guid,
        target,
        kit,
        cooldown_config,
        cooldown_seconds: cooldown,
    }))
}

/// Commit immediately after the same 3041 returned Game1047, under the same
/// identity lock. Do not call the old second-phase `data_storage_events` too.
/// A failed channel leaves the carried kit and cooldown unchanged.
pub(super) fn commit(
    room: &mut ArenaRoom,
    prepared: PreparedDelivery,
    now: Instant,
    wall_seconds: f64,
) -> Result<DeliveryFrames, Reject> {
    let member = room
        .members
        .get(&prepared.ticket)
        .ok_or(Reject::InvalidOwner)?;
    if member.player.id.get() as u64 != prepared.owner
        || member.carried_repair_kit != Some(prepared.kit)
    {
        return Err(Reject::InvalidPhase);
    }
    let state = member
        .skills
        .get(&prepared.block)
        .ok_or(Reject::MissingSkillState)?;
    if state.in_cooldown(now) {
        return Err(Reject::Cooldown);
    }
    if !room.start_repair(prepared.target, Some(prepared.kit), wall_seconds) {
        return Err(Reject::RepairUnavailable);
    }
    let member = room
        .members
        .get_mut(&prepared.ticket)
        .ok_or(Reject::InvalidOwner)?;
    let state = member
        .skills
        .get_mut(&prepared.block)
        .ok_or(Reject::MissingSkillState)?;
    let before = state.clone();
    if !state.start(&prepared.cooldown_config, now) {
        *state = before;
        room.cancel_repair(prepared.target);
        return Err(Reject::Cooldown);
    }
    member.carried_repair_kit = None;
    Ok(DeliveryFrames {
        owner_only: vec![crate::arena_messages::skill_cd_start(
            prepared.block,
            prepared.cooldown_seconds,
        )],
        room: vec![crate::arena_messages::encode_start_repair(
            prepared.target,
            crate::arena::REPAIR_PREPARE_SECONDS,
        )],
    })
}
