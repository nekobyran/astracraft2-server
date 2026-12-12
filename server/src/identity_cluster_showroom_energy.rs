//! Cluster energy owned by one live room member.
//!
//! The 402 preview and pk_battle variant use their own recovered rows.
//! Reset after an accepted non-switch cast is private compatibility policy.
//! A vehicle copy keeps the existing copy ledger as its sole energy source.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::arena::combat::{CombatCatalog, EquipmentControl, bomb_plane_flight};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::arena_cluster_tracker::{SHOWROOM_TYPE, VARIANT_SKILL, WEAPON_TYPE};
use crate::arena_copy_tank::CopyEnergy;
use crate::arena_infinite::ArenaFrame;
use crate::{fields, wire};

const MAX_ENERGY: f32 = 100.0;
const SHOWROOM_PER_SECOND: f32 = 50.0;
const PK_PER_SECOND: f32 = 0.16;
const PK_PER_DAMAGE: f32 = 0.0005;

struct Entry {
    owner: u64,
    blocks: Vec<u64>,
    energy: CopyEnergy,
}

#[derive(Default)]
pub(crate) struct RoomShowroomEnergy {
    entries: BTreeMap<MemberId, Entry>,
}

pub(crate) fn energy_frame(owner: u64, amount: f32) -> Vec<u8> {
    let mut body = wire::encode_message_id(368).expect("native Game368");
    body.extend(fields::encode_u64(owner));
    body.extend(fields::encode_f32(amount));
    body
}

fn live_equipment(
    room: &ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
) -> Option<(u64, Vec<u64>, f32)> {
    if !room.accepting_entrants
        || (matches!(room.match_type(), 1200..=1202) && room.copy_tanks.is_active(ticket))
    {
        return None;
    }
    let (physical, skill, rate) = match room.match_type() {
        402 => (SHOWROOM_TYPE, SHOWROOM_TYPE, SHOWROOM_PER_SECOND),
        1200..=1202 => (WEAPON_TYPE, VARIANT_SKILL, PK_PER_SECOND),
        _ => return None,
    };
    let member = room.members.get(&ticket)?;
    let owner = member.player.id.get() as u64;
    if !member.entered
        || member.dismantled
        || member.participation != Participation::Combat
        || !bomb_plane_flight::alive(room, owner)
    {
        return None;
    }
    let garage = crate::blueprints::garage_mode(member.plan.id);
    let blocks: Vec<_> = member
        .plan
        .plan
        .iter()
        .filter(|block| {
            block.block_type == physical
                && member.health.values().any(|health| {
                    health.block_guid == block.id && health.hp > 0
                })
                && catalog
                    .weapon(garage, block, EquipmentControl::Player)
                    .is_some_and(|weapon| weapon.weapon_type_id == skill)
        })
        .map(|block| block.id)
        .collect();
    (!blocks.is_empty()).then_some((owner, blocks, rate))
}

impl RoomShowroomEnergy {
    /// A vehicle copy changes the active equipment and uses its existing ledger.
    pub(crate) fn discard(&mut self, ticket: MemberId) {
        self.entries.remove(&ticket);
    }

    fn entry(&mut self, ticket: MemberId, owner: u64, blocks: Vec<u64>, rate: f32, now: Instant) -> &mut Entry {
        let changed = self.entries.get(&ticket).is_none_or(|entry| {
            entry.owner != owner || entry.blocks != blocks || entry.energy.per_second != rate
        });
        if changed {
            self.entries.insert(ticket, Entry {
                owner,
                blocks,
                energy: CopyEnergy::new(now, rate),
            });
        }
        self.entries.get_mut(&ticket).expect("entry just established")
    }

    pub(crate) fn tick(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        now: Instant,
        online: impl Fn(MemberId) -> bool,
    ) -> Vec<ArenaFrame> {
        let eligible: Vec<_> = room.members.keys().copied().filter_map(|ticket| {
            online(ticket)
                .then(|| live_equipment(room, catalog, ticket))
                .flatten()
                .map(|(owner, blocks, rate)| (ticket, owner, blocks, rate))
        }).collect();
        let active: BTreeSet<_> = eligible.iter().map(|(ticket, _, _, _)| *ticket).collect();
        self.entries.retain(|ticket, _| active.contains(ticket));
        let mut frames = Vec::new();
        for (ticket, owner, blocks, rate) in eligible {
            let changed = self.entries.get(&ticket).is_none_or(|entry| {
                entry.owner != owner || entry.blocks != blocks || entry.energy.per_second != rate
            });
            let entry = self.entry(ticket, owner, blocks, rate, now);
            let before = entry.energy.amount;
            entry.energy.advance(now);
            if changed || before.floor() != entry.energy.amount.floor() {
                frames.push(ArenaFrame {
                    to: Some(owner),
                    body: energy_frame(owner, entry.energy.amount),
                });
            }
        }
        frames
    }

    /// Credit only actual non-shield HP dealt by this pk_battle owner.
    /// The row has no kill bonus. Nothing is credited to a 402 preview.
    pub(crate) fn credit_settlement(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        attacker: u64,
        damage: u32,
        now: Instant,
    ) -> Vec<ArenaFrame> {
        if damage == 0 || !matches!(room.match_type(), 1200..=1202) {
            return Vec::new();
        }
        let Some(ticket) = room.members.iter().find_map(|(&ticket, member)| {
            (member.player.id.get() as u64 == attacker).then_some(ticket)
        }) else {
            return Vec::new();
        };
        let Some((owner, blocks, rate)) = live_equipment(room, catalog, ticket) else {
            return Vec::new();
        };
        let entry = self.entry(ticket, owner, blocks, rate, now);
        entry.energy.advance(now);
        let before = entry.energy.amount;
        entry.energy.amount = (before + damage as f32 * PK_PER_DAMAGE).min(MAX_ENERGY);
        if entry.energy.amount == before {
            return Vec::new();
        }
        vec![ArenaFrame { to: Some(owner), body: energy_frame(owner, entry.energy.amount) }]
    }

    pub(crate) fn ready_owner(&self, owner: u64) -> bool {
        self.entries.values().any(|entry| entry.owner == owner && entry.energy.amount >= MAX_ENERGY)
    }

    pub(crate) fn ready(&self, ticket: MemberId, block: u64) -> bool {
        self.entries.get(&ticket).is_some_and(|entry| entry.blocks.contains(&block) && entry.energy.ready())
    }

    /// The caller invokes this only after the same block receives Game1047.
    pub(crate) fn consume(&mut self, ticket: MemberId, block: u64) -> Option<(u64, Vec<u64>)> {
        let entry = self.entries.get_mut(&ticket)?;
        if !entry.blocks.contains(&block) || !entry.energy.ready() {
            return None;
        }
        entry.energy.amount = 0.0;
        Some((entry.owner, entry.blocks.clone()))
    }

    pub(crate) fn snapshot(&self, ticket: MemberId) -> Option<Vec<u8>> {
        let entry = self.entries.get(&ticket)?;
        Some(energy_frame(entry.owner, entry.energy.amount))
    }
}
