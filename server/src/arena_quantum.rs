//! Native quantum emitter launch and room-owned flight/field state.

use std::time::{Duration, Instant};

use super::{
    CombatCatalog, CombatRequest, EquippedWeapon, quantum_flight::QuantumFlight,
    skill_emitter::SkillEmitter,
};
use crate::arena::ArenaMember;
use crate::client_gameplay::ClientSnapshot;
use crate::trial_messages::BlueprintBlock;

const FIELD_TIME: Duration = Duration::from_millis(500);

pub(crate) fn manages(weapon_type: u32) -> bool {
    matches!(
        weapon_type,
        1_204_050 | 1_204_051 | 2_013_010 | 2_013_012 | 2_013_013
    )
}

pub(crate) struct RoomProjectile {
    pub(crate) flight: QuantumFlight,
    pub(crate) skin: u32,
    pub(crate) pose: ClientSnapshot,
}

impl RoomProjectile {
    pub(crate) fn from_emitter(emitter: SkillEmitter, now: Instant) -> Option<Self> {
        let flight = QuantumFlight::new(
            emitter.owner,
            emitter.weapon_type,
            emitter.block,
            emitter.guid,
            emitter.pose.pos,
            emitter.direction,
            now,
        )?;
        Some(Self {
            flight,
            skin: emitter.skin,
            pose: emitter.pose,
        })
    }

    pub(crate) fn field(&self, center: [f32; 3], now: Instant) -> RoomField {
        RoomField {
            owner: self.flight.owner,
            center,
            until: now + FIELD_TIME,
            initial_status: (self.flight.weapon_type == 2_013_010)
                .then_some((self.flight.source_block, self.skin)),
        }
    }
}

pub(crate) struct RoomField {
    pub(crate) owner: u64,
    pub(crate) center: [f32; 3],
    pub(crate) until: Instant,
    pub(crate) initial_status: Option<(u64, u32)>,
}

#[derive(Default)]
pub(crate) struct RoomQuantum {
    pub(crate) flights: Vec<RoomProjectile>,
    pub(crate) fields: Vec<RoomField>,
}

pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
) -> Option<(RoomProjectile, [Vec<u8>; 2])> {
    if weapon.config.skill_type.as_deref() != Some("skill_black_hole") {
        return None;
    }
    let (emitter, frames) = SkillEmitter::prepare(catalog, member, block, weapon, request)?;
    Some((
        RoomProjectile::from_emitter(emitter, Instant::now())?,
        frames,
    ))
}
