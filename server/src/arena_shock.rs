//! Server-owned Shock Bomb launch and direct-impact effects.

use std::time::Instant;

use super::{
    ActionRecord, CombatCatalog, CombatRequest, EquippedWeapon, quantum_flight::QuantumEnd,
    quantum_flight::QuantumEndKind, quantum_flight::QuantumFlight, raycast,
    skill_emitter::SkillEmitter,
};
use crate::arena::{ArenaMember, ArenaRoom};
use crate::arena_infinite::ArenaFrame;
use crate::arena_messages;
use crate::trial_messages::BlueprintBlock;

pub(crate) fn manages(weapon_type: u32) -> bool {
    matches!(weapon_type, 3_111_010 | 3_111_012)
}

pub(crate) fn impact_action(action: &[u8]) -> bool {
    matches!(action, b"sfx_311101002" | b"sound_31110101")
}

pub(crate) struct ShockProjectile {
    pub(crate) flight: QuantumFlight,
    pub(crate) emitter: SkillEmitter,
    force: f32,
}

pub(crate) fn prepare(
    catalog: &CombatCatalog,
    member: &ArenaMember,
    block: &BlueprintBlock,
    weapon: &EquippedWeapon,
    request: &CombatRequest,
) -> Option<(ShockProjectile, [Vec<u8>; 2])> {
    if weapon.config.skill_type.as_deref() != Some("skill_shock_bomb") {
        return None;
    }
    let (emitter, frames) = SkillEmitter::prepare(catalog, member, block, weapon, request)?;
    Some((
        ShockProjectile::from_emitter(catalog, emitter, Instant::now())?,
        frames,
    ))
}

impl ShockProjectile {
    pub(crate) fn from_emitter(
        catalog: &CombatCatalog,
        emitter: SkillEmitter,
        now: Instant,
    ) -> Option<Self> {
        let force_name = match emitter.weapon_type {
            3_111_010 => "force_3111010",
            3_111_012 => "force_3111012",
            _ => return None,
        };
        let force = catalog.actions.get(force_name)?.get("value")?.as_f64()? as f32;
        if !force.is_finite() || force <= 0.0 {
            return None;
        }
        let flight = QuantumFlight::new_shock(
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
            emitter,
            force,
        })
    }
}

#[derive(Debug)]
enum ShockEffectError {
    RecipientRotation(u64),
    ForceIdsExhausted,
}

impl ShockProjectile {
    pub(crate) fn impact(&self, room: &mut ArenaRoom, end: QuantumEnd) -> Vec<ArenaFrame> {
        let (target, block_hash, direct_enemy) = match end.kind {
            QuantumEndKind::Scene => (0, None, false),
            QuantumEndKind::Vehicle {
                guid,
                block_hash,
                hostile,
            } => (guid, Some(block_hash), hostile),
            QuantumEndKind::OrdinaryShield {
                guid, block_hash, ..
            }
            | QuantumEndKind::UltimateShield {
                guid, block_hash, ..
            } => (guid, Some(block_hash), false),
            QuantumEndKind::Building { guid, .. } => (guid, None, false),
            QuantumEndKind::Range | QuantumEndKind::Expired => return Vec::new(),
        };
        let mut output = Vec::new();
        if direct_enemy {
            match self.push(room, target) {
                Ok(Some(frame)) => output.push(frame),
                Ok(None) => {}
                Err(ShockEffectError::RecipientRotation(guid)) => {
                    eprintln!("shock bomb cannot apply force to target {guid}: invalid rotation")
                }
                Err(error) => eprintln!("shock bomb cannot apply force: {error:?}"),
            }
        }
        match self.impact_presentation(end, target, block_hash) {
            Ok(frames) => output.extend(frames),
            Err(error) => eprintln!("shock bomb impact presentation failed: {error:?}"),
        }
        output
    }

    fn push(
        &self,
        room: &mut ArenaRoom,
        target: u64,
    ) -> Result<Option<ArenaFrame>, ShockEffectError> {
        // The native direction function isn't in the available data. The
        // private pulse continues in the projectile's direction for one frame.
        let world = self.emitter.direction.map(|axis| axis * self.force);
        let Some(member) = room
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == target)
        else {
            room.bots.queue_magnet_force(target, world);
            return Ok(None);
        };
        let local = crate::munitions_scene::vehicle_local_vector(member.snapshot.rotation, world)
            .ok_or(ShockEffectError::RecipientRotation(target))?;
        let force_id = room.next_force_id;
        room.next_force_id = force_id
            .checked_add(1)
            .ok_or(ShockEffectError::ForceIdsExhausted)?;
        Ok(Some(ArenaFrame {
            to: Some(target),
            body: arena_messages::add_server_continuous_force(force_id, local, [0.0; 3], 0, 1),
        }))
    }

    fn impact_presentation(
        &self,
        end: QuantumEnd,
        target: u64,
        block_hash: Option<u32>,
    ) -> Result<Vec<ArenaFrame>, crate::fields::FieldError> {
        let point = raycast::vector(end.position);
        let mut extra = vec![
            ("hit_pos".into(), point.clone()),
            ("weapon_type".into(), self.emitter.weapon_type.into()),
            ("skin_type".into(), self.emitter.skin.into()),
        ];
        if let Some(hash) = block_hash {
            extra.push(("tgt_block_hash".into(), hash.into()));
        }
        let normal = end.normal.map(raycast::vector);
        if let Some(normal) = &normal {
            extra.push(("hit_normal".into(), normal.clone()));
        }
        let base_data = vec![
            ("pos".into(), point),
            ("skin_type".into(), self.emitter.skin.into()),
        ];
        let mut record = ActionRecord {
            action_type: b"sound_31110101".to_vec(),
            attacker: self.emitter.owner,
            block_guid: self.emitter.block,
            emit_guid: self.emitter.guid,
            target,
            session: raycast::session(),
            extra_args: raycast::pack(extra),
            data: raycast::pack(base_data.clone()),
        };
        let mut out = Vec::with_capacity(2);
        if let Some(normal) = normal {
            let mut visual = base_data;
            visual.push(("dir".into(), normal));
            let sound_data = std::mem::replace(&mut record.data, raycast::pack(visual));
            record.action_type = b"sfx_311101002".to_vec();
            out.push(ArenaFrame {
                to: None,
                body: arena_messages::combat_action(&record)?,
            });
            record.action_type = b"sound_31110101".to_vec();
            record.data = sound_data;
        }
        out.push(ArenaFrame {
            to: None,
            body: arena_messages::combat_action(&record)?,
        });
        Ok(out)
    }
}
