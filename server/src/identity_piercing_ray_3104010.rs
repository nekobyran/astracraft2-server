//! Room-side 3104010 charge and single-hit ray reconstruction.
//!
//! The recovered skill row supplies the four action lists, charge thresholds,
//! and cooldown. Saved original frames show the tier-3 pair, but do not show
//! an attributable hit or HP loss. Lower tiers follow the static row. The
//! private server retains its existing 40 HP fallback and resolves at most one
//! target per activation even though two barrel presentation actions play.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::arena::combat::{
    self, ActionRecord, CombatCatalog, CombatHit, CombatOutput, CombatRequest, EquipmentControl,
    EquippedWeapon,
};
use crate::arena::{ArenaMember, ArenaRoom, MemberId, Participation};
use crate::trial_messages::BlueprintBlock;

pub(crate) const WEAPON_TYPE: u32 = 3_104_010;
const PRE_AIM: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reject {
    WrongRequest,
    InvalidOwner,
    InvalidEquipment,
    MissingAim,
    InvalidBarrel,
    InvalidCatalog,
    Stale,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Aim {
    scene: u64,
    started: Instant,
    consumed: bool,
}

type AimKey = (MemberId, u64);

#[derive(Default)]
pub(crate) struct PiercingRayAims {
    aims: BTreeMap<AimKey, Aim>,
}

/// Prepared before the ordinary 3041 gate and committed only after its 1047.
pub(crate) struct PreparedRay {
    key: AimKey,
    aim: Aim,
    attacker: u64,
    block: u64,
    origin: [f32; 3],
    direction: [f32; 3],
    distance: f32,
    damage: u16,
    ray_action: String,
    hull_action: String,
    frames: [Vec<u8>; 2],
}

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    (block_type, weapon_type) == (WEAPON_TYPE, WEAPON_TYPE)
}

pub(crate) fn manages_action(action: &[u8]) -> bool {
    action.starts_with(b"raycast_emit_3104010_") || action.starts_with(b"damage_3104010_")
}

fn equipment<'a>(
    room: &'a ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    block_guid: u64,
) -> Result<(&'a ArenaMember, &'a BlueprintBlock, EquippedWeapon), Reject> {
    let member = room.members.get(&ticket).ok_or(Reject::InvalidOwner)?;
    let owner = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || room.combat_alive.get(&owner) == Some(&false)
        || room.has_spec_perm(owner, crate::combat_status::COMBAT_SPEC_INVISIBLE)
        || room.infinite.as_ref().is_some_and(|rules| {
            rules.phase() == crate::arena_infinite::ArenaPhase::Ended
                || rules.competitor(owner).is_some_and(|entry| !entry.alive)
        })
    {
        return Err(Reject::InvalidOwner);
    }
    let block = member
        .plan
        .plan
        .iter()
        .find(|block| block.id == block_guid && block.block_type == WEAPON_TYPE)
        .ok_or(Reject::InvalidEquipment)?;
    if !member
        .health
        .values()
        .any(|health| health.block_guid == block_guid && health.hp > 0)
    {
        return Err(Reject::InvalidEquipment);
    }
    let weapon = catalog
        .weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            EquipmentControl::Player,
        )
        .filter(|weapon| {
            manages(block.block_type, weapon.weapon_type_id)
                && weapon.config.component() == Some("skill_charge_connon")
                && weapon.config.weapon_component.as_deref() == Some("weapon_charge")
        })
        .ok_or(Reject::InvalidEquipment)?;
    Ok((member, block, weapon))
}

fn direction(value: [f32; 3]) -> Option<[f32; 3]> {
    let length = value
        .iter()
        .map(|axis| f64::from(*axis).powi(2))
        .sum::<f64>()
        .sqrt();
    (length.is_finite() && length > f64::EPSILON)
        .then(|| value.map(|axis| (f64::from(axis) / length) as f32))
}

impl PiercingRayAims {
    /// Call on the authenticated member's 1035. Repeated pre-aim updates do
    /// not restart the timer. Idle or another state clears the pending aim.
    pub(crate) fn observe_state(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        block: u64,
        state: u8,
        now: Instant,
    ) {
        let key = (ticket, block);
        if state != PRE_AIM || equipment(room, catalog, ticket, block).is_err() {
            self.aims.remove(&key);
            return;
        }
        let scene = room.scene_id();
        match self.aims.get(&key) {
            Some(aim) if aim.scene == scene => {}
            _ => {
                self.aims.insert(
                    key,
                    Aim {
                        scene,
                        started: now,
                        consumed: false,
                    },
                );
            }
        }
    }

    pub(crate) fn clear_member(&mut self, member: MemberId) {
        self.aims.retain(|(ticket, _), _| *ticket != member);
    }

    pub(crate) fn clear_block(&mut self, member: MemberId, block: u64) {
        self.aims.remove(&(member, block));
    }

    pub(crate) fn prepare(
        &self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        request: &CombatRequest,
        now: Instant,
    ) -> Result<PreparedRay, Reject> {
        let CombatRequest::Skill {
            tank_guid,
            block_guid,
            extra_kwargs,
        } = request
        else {
            return Err(Reject::WrongRequest);
        };
        let (member, block, weapon) = equipment(room, catalog, ticket, *block_guid)?;
        let attacker = member.player.id.get() as u64;
        if attacker != *tank_guid {
            return Err(Reject::InvalidOwner);
        }
        let key = (ticket, *block_guid);
        let aim = *self.aims.get(&key).ok_or(Reject::MissingAim)?;
        if aim.scene != room.scene_id() {
            return Err(Reject::Stale);
        }
        if aim.consumed {
            return Err(Reject::MissingAim);
        }

        let mut previous = 0.0_f32;
        let mut tier = 0_u8;
        let elapsed = now.saturating_duration_since(aim.started).as_secs_f32();
        for current in 1..=3 {
            let threshold = *weapon
                .config
                .charge_time
                .get(&current.to_string())
                .ok_or(Reject::InvalidCatalog)?;
            if !threshold.is_finite() || threshold <= previous {
                return Err(Reject::InvalidCatalog);
            }
            previous = threshold;
            if elapsed >= threshold {
                tier = current;
            }
        }
        let ray_action = format!("raycast_emit_{WEAPON_TYPE}_{tier}");
        let stage = weapon
            .config
            .start_action
            .get(tier.to_string())
            .and_then(serde_json::Value::as_array)
            .ok_or(Reject::InvalidCatalog)?;
        if stage
            .iter()
            .filter(|value| value.as_str() == Some(ray_action.as_str()))
            .count()
            != 2
        {
            return Err(Reject::InvalidCatalog);
        }
        let row = catalog
            .actions
            .get(&ray_action)
            .ok_or(Reject::InvalidCatalog)?;
        if row.get("template").and_then(serde_json::Value::as_str) != Some("raycast_emit")
            || row
                .get("client_perform")
                .and_then(serde_json::Value::as_u64)
                != Some(1)
        {
            return Err(Reject::InvalidCatalog);
        }
        let distance = row
            .get("distance")
            .and_then(serde_json::Value::as_f64)
            .map(|distance| distance as f32)
            .filter(|distance| distance.is_finite() && *distance > 0.0)
            .ok_or(Reject::InvalidCatalog)?;
        let hull_action = row
            .get("action")
            .and_then(|action| action.get("0"))
            .and_then(serde_json::Value::as_array)
            .and_then(|actions| {
                actions
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .find(|action| action.starts_with("damage_"))
            })
            .filter(|action| catalog.actions.contains_key(*action))
            .ok_or(Reject::InvalidCatalog)?
            .to_owned();
        let damage = combat::reported_shot_damage(block.block_type, weapon.config.damage)
            .ok_or(Reject::InvalidCatalog)?;
        let barrel = member
            .barrels
            .get(block_guid)
            .ok_or(Reject::InvalidBarrel)?;
        let first_pos = *barrel.positions.first().ok_or(Reject::InvalidBarrel)?;
        let first_dir = direction(*barrel.directions.first().ok_or(Reject::InvalidBarrel)?)
            .ok_or(Reject::InvalidBarrel)?;
        let second_pos = barrel.positions.get(1).copied().unwrap_or(first_pos);
        let second_dir = direction(barrel.directions.get(1).copied().unwrap_or(first_dir))
            .ok_or(Reject::InvalidBarrel)?;
        if !first_pos
            .iter()
            .chain(second_pos.iter())
            .all(|axis| axis.is_finite())
        {
            return Err(Reject::InvalidBarrel);
        }
        let grid = <[i16; 3]>::try_from(block.position.as_slice())
            .map_err(|_| Reject::InvalidEquipment)?;
        let block_hash = combat::grid_position_key(grid);
        // Use the server's current block position for the one authoritative
        // ray. Client socket poses remain presentation inputs only.
        let origin = crate::arena::volley::block_world_position(member.snapshot, block_hash);
        if !origin.iter().all(|axis| axis.is_finite()) {
            return Err(Reject::InvalidBarrel);
        }
        let skin = crate::arena_skills::block_skin_type(&member.plan, *block_guid);
        let session = combat::raycast::session();
        let skill_id = combat::raycast::session();
        let mut frames = Vec::with_capacity(2);
        for (barrel_idx, (pos, dir)) in [(first_pos, first_dir), (second_pos, second_dir)]
            .into_iter()
            .enumerate()
        {
            let mut extra = vec![
                ("barrel_idx".into(), (barrel_idx as u32).into()),
                ("block_type".into(), WEAPON_TYPE.into()),
                ("weapon_type".into(), WEAPON_TYPE.into()),
                ("weapon_hash".into(), block_hash.into()),
                ("skin_type".into(), skin.into()),
                ("skill_id".into(), skill_id.into()),
                ("pos".into(), combat::raycast::vector(origin)),
                ("weapon_pos".into(), combat::raycast::vector(origin)),
                ("shoot_dir".into(), combat::raycast::vector(dir)),
            ];
            if let Some(aggregate) = extra_kwargs
                .get("button_aggregate")
                .and_then(|v| v.as_bool())
            {
                extra.push(("button_aggregate".into(), aggregate.into()));
            }
            let action = ActionRecord {
                action_type: ray_action.as_bytes().to_vec(),
                attacker,
                block_guid: *block_guid,
                emit_guid: 0,
                target: 0,
                session,
                extra_args: combat::raycast::pack(extra),
                data: combat::raycast::pack(vec![
                    ("pos".into(), combat::raycast::vector(pos)),
                    ("dir".into(), combat::raycast::vector(dir)),
                    ("barrel_idx".into(), (barrel_idx as u32).into()),
                ]),
            };
            frames.push(
                crate::arena_messages::combat_action(&action)
                    .map_err(|_| Reject::InvalidCatalog)?,
            );
        }
        let frames: [Vec<u8>; 2] = frames.try_into().map_err(|_| Reject::InvalidCatalog)?;
        Ok(PreparedRay {
            key,
            aim,
            attacker,
            block: *block_guid,
            origin,
            direction: first_dir,
            distance,
            damage,
            ray_action,
            hull_action,
            frames,
        })
    }

    /// A rejected generic skill never consumes this aim or produces a shot.
    /// Accepted casts consume it before a single query and shared HP routing.
    pub(crate) fn commit(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        prepared: PreparedRay,
        output: &mut CombatOutput,
    ) -> Result<bool, Reject> {
        if !super::frames_contain_block(&output.owner, 1047, prepared.block) {
            return Ok(false);
        }
        if self.aims.get(&prepared.key) != Some(&prepared.aim)
            || room.scene_id() != prepared.aim.scene
        {
            return Err(Reject::Stale);
        }
        self.aims
            .get_mut(&prepared.key)
            .ok_or(Reject::Stale)?
            .consumed = true;
        output.owner.extend(prepared.frames.iter().cloned());
        output.observers.extend(prepared.frames);

        let Some(target) = combat::hitscan::find_target(
            room,
            prepared.attacker,
            prepared.origin,
            prepared.direction,
            prepared.distance,
        ) else {
            return Ok(true);
        };
        let target_ticket = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == target.target)
            .map(|(ticket, _)| *ticket);
        let block_type = target_ticket
            .and_then(|ticket| room.members.get(&ticket)?.health.get(&target.block_hash))
            .or_else(|| room.bots.health(target.target)?.get(&target.block_hash))
            .map(|health| health.block_type)
            .ok_or(Reject::Stale)?;
        let action =
            if combat::is_shield_block(block_type) || combat::is_ult_shield_block(block_type) {
                &prepared.ray_action
            } else {
                &prepared.hull_action
            };
        let break_core = !room
            .infinite
            .as_ref()
            .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Running);
        let outcome = match target_ticket {
            Some(ticket) => room.resolve_member_hit(
                ticket,
                target.block_hash,
                prepared.damage,
                action.as_bytes(),
                prepared.attacker,
                prepared.origin,
                break_core,
                catalog,
            ),
            None => room.resolve_bot_hit_from(
                prepared.attacker,
                target.target,
                target.block_hash,
                prepared.damage,
                action.as_bytes(),
                break_core,
                catalog,
            ),
        };
        if let Some(outcome) = outcome {
            room.reveal_after_damage(target.target);
            output.hits.push(CombatHit {
                outcome,
                attacker: prepared.attacker,
                weapon_type: WEAPON_TYPE,
            });
        }
        Ok(true)
    }
}
