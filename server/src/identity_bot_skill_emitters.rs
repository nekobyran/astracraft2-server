//! Route one accepted robot skill to the same room bodies used by players.

use std::time::Instant;

use crate::arena::combat::{CombatCatalog, EquippedWeapon, emp_trap, mines, quantum, shock};
use crate::arena::{ArenaRoom, volley};
use crate::arena_bot_skill_emitters::{self, BotSkillFamily};
use crate::arena_bots::BotFireIntent;
use crate::arena_geometry::ArenaGeometry;
use crate::munitions::SceneSweep;
use crate::munitions_scene::MunitionScene;

pub(super) fn launch(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    weapon: &EquippedWeapon,
    intent: BotFireIntent,
    geometry: &ArenaGeometry,
    now: Instant,
) -> Option<Vec<Vec<u8>>> {
    let mine_scene = if mines::manages(weapon.weapon_type_id) {
        let Some(mesh) = room.munitions.ensure_mesh(geometry) else {
            eprintln!("robot minelayer for {} has no scene mesh", intent.tank_guid);
            return None;
        };
        let mut scene = MunitionScene::from_shared(mesh);
        scene.set_tanks(volley::munition_tanks(room));
        scene.ignore_player(Some(intent.tank_guid));
        Some(scene)
    } else {
        None
    };
    let actor = room.bots.actor(intent.tank_guid)?;
    let prepared = match arena_bot_skill_emitters::prepare(
        catalog,
        actor,
        intent,
        weapon,
        geometry,
        mine_scene.as_ref().map(|scene| scene as &dyn SceneSweep),
    ) {
        Ok(prepared) => prepared?,
        Err(error) => {
            eprintln!(
                "robot skill {} for {} could not launch: {error:?}",
                weapon.weapon_type_id, intent.tank_guid
            );
            return None;
        }
    };
    let mut frames = if prepared.family == BotSkillFamily::VentureEmp {
        Vec::with_capacity(6)
    } else {
        Vec::from(prepared.frames)
    };
    let emitter = prepared.emitter;
    match prepared.family {
        BotSkillFamily::Quantum => {
            let Some(projectile) = quantum::RoomProjectile::from_emitter(emitter, now) else {
                eprintln!(
                    "robot quantum projectile {} could not start",
                    intent.tank_guid
                );
                return None;
            };
            room.quantum.flights.push(projectile);
        }
        BotSkillFamily::Shock => {
            let Some(projectile) = shock::ShockProjectile::from_emitter(catalog, emitter, now)
            else {
                eprintln!(
                    "robot shock projectile {} could not start",
                    intent.tank_guid
                );
                return None;
            };
            room.shock_projectiles.push(projectile);
        }
        BotSkillFamily::Mine => {
            let team = crate::arena_skills::team_of(room, emitter.owner);
            let projectile = match mines::MineProjectile::from_emitter(
                prepared.block_type,
                team,
                emitter,
                now,
            ) {
                Ok(projectile) => projectile,
                Err(error) => {
                    eprintln!(
                        "robot minelayer for {} could not launch: {error}",
                        intent.tank_guid
                    );
                    return None;
                }
            };
            room.minelayers.flight.push(projectile);
        }
        BotSkillFamily::VentureEmp => {
            let team = crate::arena_skills::team_of(room, emitter.owner);
            let shots = match emp_trap::venture::from_emitter(
                catalog,
                prepared.block_type,
                weapon,
                emitter,
                None,
                team,
                now,
            ) {
                Ok(shots) => shots,
                Err(error) => {
                    eprintln!(
                        "robot venture emp for {} could not launch: {error:?}",
                        intent.tank_guid
                    );
                    return None;
                }
            };
            for (projectile, emitted) in shots {
                room.emp_projectiles.push(projectile);
                frames.extend(emitted);
            }
        }
    }
    Some(frames)
}
