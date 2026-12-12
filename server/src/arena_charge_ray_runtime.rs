//! Room-owned presentation and lifecycle for a player railgun cast.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::charge_ray::{ChargeRay, ChargeRayAction};
use super::charge_ray_hit::{self, ChargeRayExecution};
use super::raycast::{pack, session, vector};
use super::{
    ActionRecord, BarrelSnapshot, CombatCatalog, CombatHit, CombatRequest, EquippedWeapon,
    SkillConfig,
};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::{BlueprintBlock, BlueprintData};

pub(crate) const WEAPON_TYPE: u32 = 3_704_010;
const PULSE_INTERVAL: Duration = Duration::from_millis(100);
const PULSE_COUNT: u32 = 10;

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    (block_type, weapon_type) == (WEAPON_TYPE, WEAPON_TYPE)
}

pub(crate) fn manages_action(name: &str) -> bool {
    matches!(
        name,
        "enable_laser"
            | "sound_370401002"
            | "raycast_emit_3704010_1"
            | "disable_laser"
            | "raycast_emit_3704010_2"
            | "damage_3704010_1"
            | "damage_3704010_3"
    )
}

#[derive(Clone, Copy)]
pub(super) struct ChargeView {
    attacker: u64,
    block_guid: u64,
    block_hash: u32,
    skin_type: u32,
    button_aggregate: bool,
    position: [f32; 3],
    direction: [f32; 3],
}

impl ChargeView {
    fn refresh(&mut self, snapshot: ClientSnapshot, barrel: &BarrelSnapshot) -> Option<()> {
        if !matches!(barrel.selected, -1 | 0)
            || !barrel
                .positions
                .first()?
                .iter()
                .all(|axis| axis.is_finite())
        {
            return None;
        }
        let raw = *barrel.directions.first()?;
        let length = raw.iter().map(|axis| axis.powi(2)).sum::<f32>().sqrt();
        if !length.is_finite() || length <= f32::EPSILON {
            return None;
        }
        let position = crate::arena::volley::block_world_position(snapshot, self.block_hash);
        if !position.iter().all(|axis| axis.is_finite()) {
            return None;
        }
        self.position = position;
        self.direction = raw.map(|axis| axis / length);
        Some(())
    }

    fn frame(self, action: ChargeRayAction, skill_id: u32) -> Vec<u8> {
        let extra_args = pack(vec![
            ("barrel_idx".into(), 0_u32.into()),
            ("block_type".into(), WEAPON_TYPE.into()),
            ("weapon_type".into(), WEAPON_TYPE.into()),
            ("weapon_hash".into(), self.block_hash.into()),
            ("skin_type".into(), self.skin_type.into()),
            ("pos".into(), vector(self.position)),
            ("weapon_pos".into(), vector(self.position)),
            ("shoot_dir".into(), vector(self.direction)),
            ("button_aggregate".into(), self.button_aggregate.into()),
            ("skill_id".into(), skill_id.into()),
        ]);
        let data = match action.action_type {
            "raycast_emit_3704010_1" | "raycast_emit_3704010_2" => {
                pack(vec![("barrel_idx".into(), 0_u32.into())])
            }
            "sound_370401002" => pack(vec![("skin_type".into(), self.skin_type.into())]),
            _ => pack(Vec::new()),
        };
        crate::arena_messages::combat_action(&ActionRecord {
            action_type: action.action_type.as_bytes().to_vec(),
            attacker: self.attacker,
            block_guid: self.block_guid,
            emit_guid: 0,
            target: 0,
            session: action.session,
            extra_args,
            data,
        })
        .expect("fixed railgun presentation is encodable")
    }
}

pub(super) fn prepare(
    attacker: u64,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    barrel: Option<&BarrelSnapshot>,
    request: &CombatRequest,
) -> Option<ChargeView> {
    if !manages(block.block_type, weapon.weapon_type_id)
        || weapon.config.component() != Some("skill_railgun")
    {
        return None;
    }
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let block_hash = super::grid_position_key(grid);
    let button_aggregate = match request {
        CombatRequest::Skill { extra_kwargs, .. } => extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        _ => return None,
    };
    let mut view = ChargeView {
        attacker,
        block_guid: block.id,
        block_hash,
        skin_type: crate::arena_skills::block_skin_type(plan, block.id),
        button_aggregate,
        position: [0.0; 3],
        direction: [0.0; 3],
    };
    view.refresh(snapshot, barrel?)?;
    Some(view)
}

struct ChargeSlot {
    view: ChargeView,
    skill_id: u32,
    config: SkillConfig,
    started: Instant,
    charge: ChargeRay,
}

#[derive(Default)]
pub(crate) struct RoomChargeRays {
    active: BTreeMap<(MemberId, u64), ChargeSlot>,
}

impl RoomChargeRays {
    pub(super) fn contains(&self, member: MemberId, block: u64) -> bool {
        self.active.contains_key(&(member, block))
    }

    pub(super) fn begin(
        &mut self,
        member: MemberId,
        view: ChargeView,
        config: &SkillConfig,
        now: Instant,
    ) -> [Vec<u8>; 2] {
        let (charge, actions) = ChargeRay::begin(session(), PULSE_INTERVAL, PULSE_COUNT)
            .expect("private railgun cadence is nonzero");
        let skill_id = session();
        let previous = self.active.insert(
            (member, view.block_guid),
            ChargeSlot {
                view,
                skill_id,
                config: config.clone(),
                started: now,
                charge,
            },
        );
        debug_assert!(previous.is_none(), "duplicate charge must fail admission");
        actions.map(|action| view.frame(action, skill_id))
    }

    pub(super) fn cancel(&mut self, member: MemberId, block: u64) -> Option<Vec<u8>> {
        let mut slot = self.active.remove(&(member, block))?;
        let action = slot.charge.cancel()?;
        Some(slot.view.frame(action, slot.skill_id))
    }

    pub(crate) fn keys(&self) -> Vec<(MemberId, u64)> {
        self.active.keys().copied().collect()
    }
}

#[derive(Default)]
pub(crate) struct ChargeStep {
    pub(crate) frames: Vec<Vec<u8>>,
    pub(crate) hits: Vec<CombatHit>,
}

impl ChargeSlot {
    fn disable(&mut self, step: &mut ChargeStep) {
        if let Some(disable) = self.charge.cancel() {
            step.frames.push(self.view.frame(disable, self.skill_id));
        }
    }

    fn shoot(
        &mut self,
        room: &mut ArenaRoom,
        catalog: &CombatCatalog,
        action: ChargeRayAction,
        step: &mut ChargeStep,
    ) -> bool {
        // Keep the existing private HP fallback when the catalog has no
        // independently recovered railgun damage number.
        let damage = self.config.damage.unwrap_or(super::DAMAGE_4020);
        match charge_ray_hit::execute(
            room,
            &mut self.charge,
            action,
            self.view.attacker,
            self.view.block_guid,
            damage,
            catalog,
        ) {
            ChargeRayExecution::Fired {
                session,
                phase: _,
                hit,
            } => {
                debug_assert_eq!(session, action.session);
                step.frames.push(self.view.frame(action, self.skill_id));
                step.hits.extend(hit);
                true
            }
            ChargeRayExecution::InvalidEmitter { disable } => {
                if let Some(disable) = disable {
                    step.frames.push(self.view.frame(disable, self.skill_id));
                }
                false
            }
            ChargeRayExecution::AlreadyUsed => {
                self.disable(step);
                false
            }
        }
    }
}

pub(crate) fn advance(
    room: &mut ArenaRoom,
    member_id: MemberId,
    block_guid: u64,
    allowed: bool,
    catalog: &CombatCatalog,
    now: Instant,
) -> ChargeStep {
    let mut step = ChargeStep::default();
    let Some(mut slot) = room.charge_rays.active.remove(&(member_id, block_guid)) else {
        return step;
    };
    let current_aim = allowed
        && room.geometry.is_some()
        && room.members.get(&member_id).is_some_and(|member| {
            member.entered
                && !member.dismantled
                && member.participation == Participation::Combat
                && member
                    .barrels
                    .get(&block_guid)
                    .is_some_and(|barrel| slot.view.refresh(member.snapshot, barrel).is_some())
        });
    let keep = if !current_aim {
        slot.disable(&mut step);
        false
    } else if let Some(action) = slot
        .charge
        .poll(now.saturating_duration_since(slot.started))
    {
        if !slot.shoot(room, catalog, action, &mut step) {
            false
        } else if let Some(finish) = slot.charge.finish(true) {
            step.frames
                .push(slot.view.frame(finish.disable, slot.skill_id));
            if let Some(action) = finish.release {
                slot.shoot(room, catalog, action, &mut step);
            }
            false
        } else {
            true
        }
    } else {
        true
    };
    if keep {
        room.charge_rays
            .active
            .insert((member_id, block_guid), slot);
    } else if let Some(state) = room
        .members
        .get_mut(&member_id)
        .and_then(|member| member.skills.get_mut(&block_guid))
    {
        state.stop(&slot.config, now);
    }
    step
}
