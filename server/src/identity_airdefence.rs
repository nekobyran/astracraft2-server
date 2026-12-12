//! Room ownership for client-performed 3704020 shots.
//!
//! The existing 1033 handler remains responsible for accepting and relaying
//! presentation records. This module observes an already accepted emit and
//! never produces a second 1038. The lock observer is informative: its
//! private target choice is not evidence of the client's actual lock and
//! must not reject an otherwise valid client action.
//!
//! Flight uses the 3040 fake socket, reported force direction, private speed
//! and centre-line collision from `arena_airdefence`. Existing room scene and
//! builder geometry are shared with the 3604010 flight. Tank and shield
//! contacts are block proxies, not the original expanded shield surface.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use super::{
    IdentityCore, IdentityError, identity_gravity_gun, identity_guide_3604010, identity_magnet,
    unix_millis,
};
use crate::arena::combat::{ActionRecord, CombatCatalog, EquipmentControl};
use crate::arena::{ArenaRoom, HitOutcome, MemberId, Participation};
use crate::arena_airdefence::{
    self as air, AirDefenceContactKind, AirDefenceEnd, AirDefenceError, AirDefenceFlight,
    AirDefenceLock, AirDefenceTarget,
};
use crate::arena_guide_3604010::GuideContactKind;
use crate::arena_infinite::{ArenaPhase, DamageSource};
use crate::munitions::{MunitionOrigin, SceneSweep, SweepTarget, Vec3};

pub(crate) fn manages(block_type: u32, weapon_type: u32) -> bool {
    block_type == air::WEAPON_TYPE && weapon_type == air::WEAPON_TYPE
}

#[derive(Debug)]
pub(crate) enum AirDefenceAdmissionError {
    InvalidOwner,
    WrongWeapon,
    MissingBarrel,
    MissingSkill,
    Domain(AirDefenceError),
}

struct AirDefenceProjectile {
    owner: MemberId,
    attacker: u64,
    attacker_pos: Vec3,
    flight: AirDefenceFlight,
    last_tick: Instant,
}

#[derive(Default)]
pub(crate) struct RoomAirDefence {
    locks: BTreeMap<(MemberId, u64), AirDefenceLock>,
    projectiles: Vec<AirDefenceProjectile>,
}

impl RoomAirDefence {
    /// Observe the latest 3040 aim if the caller has a scene view. The result
    /// is private server tracking only; a missing result never rejects 1033.
    pub(crate) fn observe_aim(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        block_guid: u64,
        scene: &dyn SceneSweep,
        now: Instant,
    ) -> Option<AirDefenceTarget> {
        let key = (ticket, block_guid);
        let ready = (|| {
            let member = room.members.get(&ticket)?;
            let owner = member.player.id.get() as u64;
            if !member.entered
                || member.dismantled
                || member.participation != Participation::Combat
                || !crate::arena::combat::bomb_plane_flight::alive(room, owner)
            {
                return None;
            }
            let block = member
                .plan
                .plan
                .iter()
                .find(|block| block.id == block_guid)?;
            let weapon = catalog.weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                EquipmentControl::Player,
            )?;
            if !manages(block.block_type, weapon.weapon_type_id) {
                return None;
            }
            let barrel = member.barrels.get(&block_guid)?;
            let index = usize::try_from(barrel.selected).unwrap_or(0);
            Some((
                owner,
                *barrel.positions.get(index)?,
                *barrel.directions.get(index)?,
            ))
        })();
        let Some((owner, position, direction)) = ready else {
            self.locks.remove(&key);
            return None;
        };
        self.locks
            .entry(key)
            .or_default()
            .observe(room, owner, position, direction, scene, now)
    }

    /// Add a trajectory for an already admitted native emit. The caller must
    /// still forward the original action even if this optional tracking fails.
    pub(crate) fn accept_report(
        &mut self,
        room: &ArenaRoom,
        catalog: &CombatCatalog,
        ticket: MemberId,
        action: &ActionRecord,
        scene: &dyn SceneSweep,
        now: Instant,
    ) -> Result<bool, AirDefenceAdmissionError> {
        if action.action_type != b"emit_3704020" {
            return Ok(false);
        }
        let member = room
            .members
            .get(&ticket)
            .ok_or(AirDefenceAdmissionError::InvalidOwner)?;
        let owner = member.player.id.get() as u64;
        if action.attacker != owner
            || !member.entered
            || member.dismantled
            || member.participation != Participation::Combat
            || !crate::arena::combat::bomb_plane_flight::alive(room, owner)
        {
            return Err(AirDefenceAdmissionError::InvalidOwner);
        }
        let block = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == action.block_guid)
            .ok_or(AirDefenceAdmissionError::WrongWeapon)?;
        let weapon = catalog
            .weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                EquipmentControl::Player,
            )
            .filter(|weapon| {
                manages(block.block_type, weapon.weapon_type_id)
                    && weapon.config.component() == Some("skill_air_defense_artillery")
            })
            .ok_or(AirDefenceAdmissionError::WrongWeapon)?;
        if !member
            .health
            .values()
            .any(|health| health.block_guid == block.id && health.hp > 0)
        {
            return Err(AirDefenceAdmissionError::WrongWeapon);
        }
        let barrel = member
            .barrels
            .get(&block.id)
            .ok_or(AirDefenceAdmissionError::MissingBarrel)?;
        let skill = member
            .skills
            .get(&block.id)
            .ok_or(AirDefenceAdmissionError::MissingSkill)?;
        let origin = MunitionOrigin {
            owner,
            team: u32::from(room.combat_teams.get(&owner).copied().unwrap_or(0)),
            weapon: u64::from(weapon.weapon_type_id),
            block: block.id,
        };
        let flight = AirDefenceFlight::from_action(
            origin,
            block,
            member.snapshot,
            barrel,
            skill,
            action,
            scene,
        )
        .map_err(AirDefenceAdmissionError::Domain)?;
        self.projectiles.push(AirDefenceProjectile {
            owner: ticket,
            attacker: owner,
            attacker_pos: member.snapshot.pos,
            flight,
            last_tick: now,
        });
        Ok(true)
    }

    /// Called when a room member leaves or their game session is retired.
    pub(crate) fn remove_owner(&mut self, owner: MemberId) {
        self.locks.retain(|(ticket, _), _| *ticket != owner);
        self.projectiles.retain(|shot| shot.owner != owner);
    }

    pub(crate) fn clear(&mut self) {
        self.locks.clear();
        self.projectiles.clear();
    }
}

pub(super) fn accept_room_report(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    ticket: MemberId,
    action: &ActionRecord,
    fallback: &crate::arena_geometry::ArenaGeometry,
    placements: Option<&crate::arena_skills::PlacedSkills>,
    now: Instant,
) {
    let geometry = room.geometry.as_deref().unwrap_or(fallback);
    let Some(mesh) = room.munitions.ensure_mesh(geometry) else {
        eprintln!("air defence report has no room collision mesh");
        return;
    };
    let scene = identity_guide_3604010::RoomScene::new(
        room, mesh, Arc::new(crate::arena::volley::munition_tanks(room)), placements, action.attacker,
    );
    let mut airdefence = std::mem::take(&mut room.airdefence);
    let result = airdefence.accept_report(room, catalog, ticket, action, &scene, now);
    room.airdefence = airdefence;
    if let Err(error) = result {
        eprintln!("air defence report not tracked: {error:?}");
    }
}

fn settle_shield<F>(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    shot: &AirDefenceProjectile,
    target: SweepTarget,
    now: Instant,
    online: &F,
) -> Option<HitOutcome>
where
    F: Fn(MemberId) -> bool,
{
    let hash = u32::try_from(target.block).ok()?;
    let member = room
        .members
        .iter()
        .find(|(_, member)| member.player.id.get() as u64 == target.player)
        .map(|(&ticket, _)| ticket);
    let robot = member.is_none();
    if member.is_some_and(|ticket| {
        !online(ticket)
            || room.members[&ticket]
                .protected_until
                .is_some_and(|until| now < until)
    }) || (robot && room.bots.is_protected(target.player))
        || !crate::arena::combat::bomb_plane_flight::hostile(
            room,
            shot.attacker,
            target.player,
            robot,
            now,
        )
        || identity_guide_3604010::shield_kind(room, target) != GuideContactKind::OrdinaryShield
    {
        return None;
    }
    let action = air::contact_actions(AirDefenceContactKind::OrdinaryShield)
        .iter()
        .find(|name| name.starts_with("attr_subshield_"))?;
    let Some(damage) = catalog.shield_damage_for_action(action.as_bytes()) else {
        eprintln!("air defence shield action {action} has no recovered pool damage");
        return None;
    };
    match member {
        Some(ticket) => room.resolve_member_shield_hit(
            ticket,
            hash,
            damage,
            action.as_bytes(),
            shot.attacker,
            shot.attacker_pos,
            catalog,
        ),
        None => room.resolve_bot_shield_hit(
            shot.attacker,
            target.player,
            hash,
            damage,
            action.as_bytes(),
            catalog,
        ),
    }
}

/// Return a hit only for the first observed ordinary-shield block contact.
fn advance_projectile<F>(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    shot: &mut AirDefenceProjectile,
    scene: &dyn SceneSweep,
    now: Instant,
    online: &F,
) -> (bool, Option<HitOutcome>)
where
    F: Fn(MemberId) -> bool,
{
    let Some(elapsed) = now.checked_duration_since(shot.last_tick) else {
        eprintln!("air defence projectile received non-monotonic room time");
        return (false, None);
    };
    let tick = shot.flight.advance(elapsed, scene);
    shot.last_tick = now;
    let hit = match tick.end {
        Some(AirDefenceEnd::Contact {
            target: Some(target),
            ..
        }) => settle_shield(room, catalog, shot, target, now, online),
        _ => None,
    };
    (tick.finished, hit)
}

impl IdentityCore {
    /// Advance privately reconstructed contacts; native clients already own
    /// their launch visuals and do not receive a server-created emitter.
    pub(super) fn tick_room_airdefence(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let allowed = self.held_weapons_allowed(room_id);
            let sessions = &self.game_sessions;
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let running = allowed
                && room.accepting_entrants
                && !room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == ArenaPhase::Ended);
            if !running {
                room.airdefence.clear();
                continue;
            }
            if room.airdefence.projectiles.is_empty() {
                continue;
            }
            identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
            let geometry = room
                .geometry
                .clone()
                .unwrap_or_else(|| self.arena_geometry.clone());
            let Some(mesh) = room.munitions.ensure_mesh(&geometry) else {
                eprintln!("air defence flights ended because room {room_id} has no collision mesh");
                room.airdefence.clear();
                continue;
            };
            let tanks = Arc::new(crate::arena::volley::munition_tanks(room));
            let online = |ticket: MemberId| {
                identity_gravity_gun::session_can_control(
                    sessions.get(&ticket).and_then(Option::as_ref),
                    room_id,
                )
            };
            let mut hits = Vec::new();
            for mut shot in std::mem::take(&mut room.airdefence.projectiles) {
                let owner_live = online(shot.owner)
                    && room.members.get(&shot.owner).is_some_and(|member| {
                        member.player.id.get() as u64 == shot.attacker
                            && member.entered
                            && !member.dismantled
                            && member.participation == Participation::Combat
                    })
                    && crate::arena::combat::bomb_plane_flight::alive(room, shot.attacker);
                if !owner_live {
                    shot.flight.cancel();
                    continue;
                }
                let scene = identity_guide_3604010::RoomScene::new(
                    room,
                    Arc::clone(&mesh),
                    Arc::clone(&tanks),
                    self.skill_placements.get(&room_id),
                    shot.attacker,
                );
                let (finished, hit) =
                    advance_projectile(room, &self.config.combat, &mut shot, &scene, now, &online);
                if let Some(hit) = hit {
                    hits.push((hit, shot.attacker));
                }
                if !finished {
                    room.airdefence.projectiles.push(shot);
                }
            }
            for (outcome, attacker) in hits {
                let at = unix_millis()? as f64 / 1000.0;
                let tick = self.room_hit_tick(
                    room_id,
                    outcome,
                    DamageSource::shot_by(attacker, air::WEAPON_TYPE),
                    at,
                )?;
                self.apply_arena_tick(room_id, None, tick)?;
            }
        }
        Ok(())
    }
}


