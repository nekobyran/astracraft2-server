//! Private room-scoped correlation of native NPC raycasts.
#[path = "arena_mortar.rs"]
pub(crate) mod mortar;
#[path = "arena_tracker.rs"]
pub(crate) mod tracker;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::arena::combat::{
    BlockHealth, CombatCatalog, GrenadeBlast, SkillConfig, decode_grid_position_key,
};
use crate::arena::{ArenaRoom, HitOutcome, Participation};
use crate::arena_bot_runtime::BotProjectile;
use crate::arena_bots::BotFireIntent;
use crate::arena_messages::EmitterDestroyReason;
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{
    MunitionEngine, MunitionEvent, MunitionKind, MunitionOrigin, MunitionSpec,
    encode_bomb_drone_explode, encode_mine_explode,
};
use crate::munitions_scene::{MunitionScene, TankColliders, TriangleScene};

const RETAINED_VOLLEYS: usize = 4096;
const RETAINED_MISSILES: usize = 512;
pub const MARKER: &[u8] = b"_astracraft_volley_v1";
pub const EXTRA_KEY: &str = "astracraft_volley";

/// One blueprint grid cell is 10 scene units (`README` BLOCK_SIZE).
pub const BLOCK_SIZE: f32 = 10.0;
const GRENADE_SCENE_GRAVITY: f32 = 300.0;

                                                                               /// (`results[id=3204010]`): the 2023 player table's right row 12 gives 300
/// module / 300 core for 辉光, and the client's `attr_subshield_3204010=500`
/// plus the `10401` cannon icon fix the identity. The shared recovered table
/// does not carry this row yet, so consume the accepted value here; once
/// `weapon_damage.json` carries it, `config.damage` takes precedence.
const P1_3204010_DAMAGE: u16 = 300;

/// Blast envelope used for the server-authoritative missile explosion. The
/// recovered weapon rows carry no `explode_range` for the missile family, so
/// the private server settles one tank hull (four cells) around the last
/// client-reported flight sample instead of inventing per-missile numbers.
pub const MISSILE_BLAST_RADIUS: f32 = 4.0 * BLOCK_SIZE;

/// One tank's live blocks already placed in world space, plus the bounds of
/// their centres grown by half a cell. Built once per tick so each shell only
/// does a segment test instead of re-decoding and re-rotating every block.
struct TankCollider {
    guid: u64,
    team: Option<u8>,
    low: [f32; 3],
    high: [f32; 3],
    blocks: Vec<(u32, [f32; 3])>,
}

fn push_collider(
    out: &mut Vec<TankCollider>,
    guid: u64,
    team: Option<u8>,
    eligible: bool,
    snapshot: ClientSnapshot,
    health: &BTreeMap<u32, BlockHealth>,
) {
    if !eligible {
        return;
    }
    let mut blocks = Vec::with_capacity(health.len());
    let mut low = [f32::INFINITY; 3];
    let mut high = [f32::NEG_INFINITY; 3];
    for (key, block) in health {
        if block.hp == 0 {
            continue;
        }
        let center = block_world_position(snapshot, *key);
        for axis in 0..3 {
            low[axis] = low[axis].min(center[axis] - BLOCK_SIZE * 0.5);
            high[axis] = high[axis].max(center[axis] + BLOCK_SIZE * 0.5);
        }
        blocks.push((*key, center));
    }
    if !blocks.is_empty() {
        out.push(TankCollider {
            guid,
            team,
            low,
            high,
            blocks,
        });
    }
}

/// Snapshot of every tank the shells can hit this tick, in the original
/// member-then-bot order that resolves exact-distance ties.
fn tank_colliders(room: &ArenaRoom) -> Vec<TankCollider> {
    let alive = |guid: u64| {
        room.infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
    };
    let mut out = Vec::new();
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        let eligible = member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
            && alive(guid)
            && room.combat_alive.get(&guid) != Some(&false);
        push_collider(
            &mut out,
            guid,
            room.combat_teams.get(&guid).copied(),
            eligible,
            member.snapshot,
            &member.health,
        );
    }
    for guid in room.bots.guids() {
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        let Some(health) = room.bots.health(guid) else {
            continue;
        };
        let eligible =
            actor.is_alive() && alive(guid) && room.combat_alive.get(&guid) != Some(&false);
        push_collider(
            &mut out,
            guid,
            room.combat_teams.get(&guid).copied(),
            eligible,
            actor.snapshot(),
            health,
        );
    }
    out
}

/// Closest approach of one shell segment to a block centre, or `None` when the
/// segment misses the block's half-cell envelope.
fn segment_block(
    start: [f32; 3],
    step: [f32; 3],
    length2: f32,
    center: [f32; 3],
) -> Option<(f32, [f32; 3])> {
    let t = if length2 == 0.0 {
        0.0
    } else {
        let along = (0..3)
            .map(|i| (center[i] - start[i]) * step[i])
            .sum::<f32>()
            / length2;
        along.clamp(0.0, 1.0)
    };
    let point: [f32; 3] = std::array::from_fn(|i| start[i] + step[i] * t);
    let d2: f32 = (0..3).map(|i| (center[i] - point[i]).powi(2)).sum();
    (d2 <= (BLOCK_SIZE * 0.5).powi(2)).then_some((t, point))
}

/// Conservative slab test: the segment `start + step * t`, `t` in `[0, 1]`,
/// intersects the axis-aligned box. A block hit implies a box hit, so a false
/// result can safely skip every block of the tank.
fn segment_hits_aabb(start: [f32; 3], step: [f32; 3], low: [f32; 3], high: [f32; 3]) -> bool {
    let mut enter = 0.0f32;
    let mut exit = 1.0f32;
    for axis in 0..3 {
        if step[axis].abs() <= f32::EPSILON {
            if start[axis] < low[axis] || start[axis] > high[axis] {
                return false;
            }
        } else {
            let inv = 1.0 / step[axis];
            let near = (low[axis] - start[axis]) * inv;
            let far = (high[axis] - start[axis]) * inv;
            enter = enter.max(near.min(far));
            exit = exit.min(near.max(far));
            if enter > exit {
                return false;
            }
        }
    }
    true
}

/// One shell after the room's munition step. The legacy correlation pellet and
/// the authoritative engine shot both report through this shape, so the
/// identity layer settles them with one code path.
pub struct BotShellHit {
    pub intent: BotFireIntent,
    pub weapon_type: u32,
    pub damage: u16,
    pub position: [f32; 3],
    /// The damage was already attenuated from the real world impact point.
    /// The identity layer must not enqueue another direct-hit splash.
    pub area: bool,
}

impl BotShellHit {
    fn from_projectile(projectile: BotProjectile) -> Self {
        Self {
            intent: projectile.intent,
            weapon_type: projectile.weapon_type,
            damage: projectile.damage,
            position: projectile.position,
            area: false,
        }
    }
}

/// Advance grenade shells against the current live block positions, not the
/// positions predicted when the robot fired. A shell stops on scene geometry.
pub fn advance_bot_projectiles(
    room: &mut ArenaRoom,
    geometry: &crate::arena_geometry::ArenaGeometry,
) -> Vec<(BotShellHit, Option<(u64, u32)>)> {
    if room.bots.projectiles.is_empty() {
        return Vec::new();
    }
    let mut complete = Vec::new();
    let mut flying = Vec::new();
    // Every shell in this tick shares one transformed block table.
    let tanks = tank_colliders(room);
    for mut shell in std::mem::take(&mut room.bots.projectiles) {
        let gravity = room.bots.projectile_gravity(shell.weapon_type);
        let start = shell.position;
        // The first-stage 1004021 uses its recovered 35-unit acquisition
        // distance. Do not let a partial last simulation tick extend it.
        let step_seconds = if room.bots.first_stage_npc() == Some(shell.intent.tank_guid)
            && shell.weapon_type == 1_004_021
        {
            crate::arena::BOT_TICK_SECONDS.min(shell.remaining.max(0.0))
        } else {
            crate::arena::BOT_TICK_SECONDS
        };
        let step = shell.velocity.map(|v| v * step_seconds);
        let end = std::array::from_fn(|i| start[i] + step[i]);
        let length2: f32 = step.iter().map(|v| v * v).sum();
        let shooter_team = room.combat_teams.get(&shell.intent.tank_guid).copied();
        let mut closest: Option<(f32, u64, u32, [f32; 3])> = None;
        for tank in &tanks {
            if tank.guid == shell.intent.tank_guid
                || tank.team.zip(shooter_team).is_some_and(|(a, b)| a == b)
                || !segment_hits_aabb(start, step, tank.low, tank.high)
            {
                continue;
            }
            for (key, center) in &tank.blocks {
                if let Some((t, point)) = segment_block(start, step, length2, *center) {
                    if closest.as_ref().is_none_or(|entry| t < entry.0) {
                        closest = Some((t, tank.guid, *key, point));
                    }
                }
            }
        }
        if let Some((_, guid, key, point)) = closest {
            if geometry.line_of_sight(start, point) == Some(true) {
                shell.position = point;
                complete.push((BotShellHit::from_projectile(shell), Some((guid, key))));
                continue;
            }
        }
        shell.position = end;
        shell.velocity[1] -= gravity * crate::arena::BOT_TICK_SECONDS;
        shell.remaining -= crate::arena::BOT_TICK_SECONDS;
        if shell.remaining <= 0.0 || geometry.line_of_sight(start, end) != Some(true) {
            complete.push((BotShellHit::from_projectile(shell), None));
        } else {
            flying.push(shell);
        }
    }
    room.bots.projectiles = flying;
    complete
}

/// Why a recovered weapon row cannot produce an authoritative munition.
///
/// The field name is the recovered catalog key that the row does not carry.
/// A blocked row keeps the previous ad-hoc behaviour instead of inventing a
/// value: the bomb-projector family states `muzzle_velocity`/`max_distance`
/// but no HP damage at all, and `damage_4100_*` action rows only carry
/// `drop_impulse`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MunitionBlocked {
    pub weapon: u32,
    pub field: &'static str,
}

/// One live engine munition, correlated back to the robot shot and the block
/// that fired it.
struct MunitionShell {
    intent: BotFireIntent,
    weapon_type: u32,
    damage: u16,
    kind: MunitionKind,
    /// Engine envelope, retained for non-grenade projectile behavior.
    blast_radius: f32,
    /// Only a catalog-confirmed grenade uses radial attenuation on a world
    /// collision. The identity layer resolves the same `damage_<weapon>_0`
    /// row.
    grenade_blast: Option<GrenadeBlast>,
    /// GUID of the firing block, used by Game349/2176 `emitter_id`.
    block: u64,
    visual: Option<MunitionVisual>,
}

#[derive(Clone, Copy)]
struct MunitionVisual {
    guid: u64,
    rotation: [f32; 4],
    frame_cnt: u32,
    ticks_since_update: u8,
    skin_type: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct PlayerEmitterVisual<'a> {
    action_id: &'a [u8],
    frame_cnt: u32,
    skin_type: u32,
    button_aggregate: Option<bool>,
}

impl MunitionShell {
    fn hit(&self, position: [f32; 3]) -> BotShellHit {
        BotShellHit {
            intent: self.intent,
            weapon_type: self.weapon_type,
            damage: self.damage,
            position,
            area: false,
        }
    }

    fn blast_hit(&self, position: [f32; 3], damage: u16) -> BotShellHit {
        let mut hit = self.hit(position);
        hit.damage = damage;
        hit.area = true;
        hit
    }
}

#[derive(Default)]
struct OwnerMunitions {
    engine: Option<MunitionEngine>,
    shells: BTreeMap<crate::munitions::MunitionId, MunitionShell>,
}

/// Room-owned munition worlds, one fixed-step engine per firing tank.
///
/// The engine needs the scene to answer "what is behind this tank", and a
/// shell that leaves its own barrel immediately touches its own hull. One
/// engine per owner lets each shooter skip exactly one tank while every other
/// tank stays hittable by every other shell.
#[derive(Default)]
pub struct RoomMunitions {
    mesh: Option<Arc<TriangleScene>>,
    /// `(geometry address, vertex count, index count)` of the cached mesh.
    mesh_key: Option<(usize, usize, usize)>,
    /// Diagnostics: how many `TriangleScene` indexes were built for this room.
    pub mesh_builds: usize,
    owners: BTreeMap<u64, OwnerMunitions>,
    pub(crate) tracker_pending: tracker::PendingTrackers,
    pub(crate) mortar_pending: mortar::PendingMortars,
    /// Terminal Game349/2176 frames produced by this step.
    pub frames: Vec<Vec<u8>>,
    /// Entity pose and deletion frames paired with the owner to exclude.
    /// The caller drains this queue after every room tick.
    pub observer_frames: Vec<(u64, Vec<u8>)>,
    /// Last blocked field per weapon row; the identity layer logs the first
    /// occurrence and keeps the legacy path running.
    pub blocked: BTreeMap<u32, &'static str>,
}

impl RoomMunitions {
    pub fn live_count(&self) -> usize {
        self.owners
            .values()
            .filter_map(|owner| owner.engine.as_ref())
            .map(MunitionEngine::live_count)
            .sum()
    }

    pub fn needs_tick(&self) -> bool {
        self.live_count() > 0 || !self.tracker_pending.is_empty() || !self.mortar_pending.is_empty()
    }

    /// Record why a weapon row stayed on the legacy path.
    pub fn block(&mut self, weapon: u32, field: &'static str) {
        self.blocked.insert(weapon, field);
    }

    pub(crate) fn ensure_mesh(
        &mut self,
        geometry: &crate::arena_geometry::ArenaGeometry,
    ) -> Option<Arc<TriangleScene>> {
        // The cache must be checked before anything touches the mesh data:
        // a room with live munitions steps this on every 30 Hz tick.
        let (vertices, indices) = geometry.triangle_slices();
        let known = geometry.known_bounds();
        let key = (
            std::ptr::from_ref(geometry) as usize,
            vertices.len(),
            indices.len(),
        );
        if self.mesh_key == Some(key)
            && let Some(mesh) = &self.mesh
        {
            return Some(Arc::clone(mesh));
        }
        let domain = crate::munitions::Bounds {
            min: known.min,
            max: known.max,
        };
        let scene = TriangleScene::from_triangles(vertices, indices, domain).ok()?;
        let mesh = Arc::new(scene);
        self.mesh = Some(Arc::clone(&mesh));
        self.mesh_key = Some(key);
        self.mesh_builds += 1;
        Some(mesh)
    }
}

/// Build a `MunitionSpec` from one recovered weapon row.
///
/// Only fields the catalog really carries are used. The row in
/// `player_projectile_without_damage_value` keeps a server body with zero
/// settlement because its action row has no HP number; every other missing
/// required key is reported instead of substituted. `3204010` consumes its
/// recovered 300 module/core row.
pub fn munition_spec(
    catalog: &CombatCatalog,
    config: &SkillConfig,
) -> Result<MunitionSpec, &'static str> {
    // `5104011` names a real damage/overlap action but carries no module HP
    // number. Keep its room body authoritative with a zero settlement instead
    // of substituting 40 or `drop_impulse`.
    let damage = match config.damage.filter(|damage| *damage > 0) {
        Some(damage) => damage,
        None if config.type_id == Some(3_204_010) => P1_3204010_DAMAGE,
        None if config
            .type_id
            .is_some_and(player_projectile_without_damage_value) =>
        {
            0
        }
        None => return Err("damage"),
    };
    let component = config.weapon_component.as_deref();
    let skill = config.component.as_deref().or(config.skill_type.as_deref());
    let emitter = catalog.emitter_profile(config);
    let grenade = component == Some("weapon_projectile")
        && matches!(
            config.emitter_action_id(),
            Some("emit_4100" | "emit_4101" | "emit_4004102")
        );
    let kind = match component {
        Some("weapon_projectile") if grenade => MunitionKind::Grenade,
        Some("weapon_bomb_drone") => MunitionKind::BombDrone,
        Some("weapon_missile") => return Err("missile_path"),
        _ if skill == Some("skill_minelayer") => {
            // A mine needs `arm_delay` and `trigger_radius`; neither row has
            // them, and a zero radius would arm a dud that never triggers.
            return Err("arm_delay");
        }
        _ if emitter.and_then(|row| row.geom_type) == Some(3) => MunitionKind::Mine,
        _ => MunitionKind::LineProjectile,
    };
    let bomb_drone = kind == MunitionKind::BombDrone;
    let emitter_force = emitter.and_then(|row| row.force);
    let speed = if grenade {
        emitter_force.or(config.muzzle_velocity)
    } else {
        config.muzzle_velocity.or(emitter_force)
    }
    .filter(|speed| *speed > 0.0)
    .ok_or("muzzle_velocity")?;
    let emitter_range = emitter.and_then(|row| row.max_range);
    let max_range = if grenade {
        emitter_range.or(config.max_distance)
    } else {
        config.max_distance.or(emitter_range)
    }
    .filter(|range| *range > 0.0)
    .ok_or("max_distance")?;
    // The emitter row is the body that actually moves; the skill row can
    // carry a launcher default (`12030` has 0 there while `emit_12030` has
    // 50). Prefer a positive body gravity, then the skill value.
    let emitter_gravity = emitter.and_then(|row| row.gravity);
    let gravity = if grenade {
        emitter_gravity.unwrap_or(GRENADE_SCENE_GRAVITY)
    } else {
        emitter_gravity
            .filter(|gravity| *gravity > 0.0)
            .or(config.custom_gravity)
            .unwrap_or(0.0)
    };
    if !gravity.is_finite() || gravity < 0.0 {
        return Err("custom_gravity");
    }
    let kind = if kind == MunitionKind::LineProjectile && gravity > 0.0 {
        MunitionKind::MortarArc
    } else {
        kind
    };
    let emitter_lifetime = emitter.and_then(|row| row.lifetime);
    let lifetime = if grenade {
        emitter_lifetime.or(config.persist_time)
    } else {
        config.persist_time.or(emitter_lifetime)
    }
    .filter(|lifetime| lifetime.is_finite() && *lifetime > 0.0)
    .unwrap_or(0.0);
    // The native grenade launcher scales its force and horizontal range
    // into scene units. Other projectile rows keep their own unit contracts.
    let distance_scale = if grenade { BLOCK_SIZE } else { 1.0 };
    // `emit_*.geom.size` is the body collider, not an explosion radius. The
    // zero-damage bodies and 3204010 have no recovered blast radius, so only
    // a direct hit may settle them.
    let no_splash = bomb_drone || config.type_id.is_some_and(player_projectile_single_point);
    Ok(MunitionSpec {
        kind,
        damage: f32::from(damage),
        speed: speed * distance_scale,
        gravity,
        max_range: max_range * distance_scale,
        lifetime,
        // `emit_3204020.geom.size` is the body collider, not an explosion
        // radius. No radius was recovered for the drone, so only a direct
        // hit may settle damage.
        blast_radius: if no_splash {
            0.0
        } else {
            catalog.blast_radius(config).unwrap_or(0.0)
        },
        turn_rate: if bomb_drone {
            emitter.and_then(|row| row.max_steering_v).unwrap_or(0.0)
        } else {
            0.0
        },
        thrust: if bomb_drone {
            emitter.and_then(|row| row.thrust).unwrap_or(0.0)
        } else {
            0.0
        },
        drag: if bomb_drone {
            emitter.and_then(|row| row.drag).unwrap_or(0.0)
        } else {
            0.0
        },
        mass: if bomb_drone {
            emitter.and_then(|row| row.mass).unwrap_or(0.0)
        } else {
            0.0
        },
        ..MunitionSpec::NONE
    })
}

fn shell_damage(spec: &MunitionSpec) -> u16 {
    spec.damage.round().clamp(0.0, f32::from(u16::MAX)) as u16
}

/// Accepted room-owned projectile blocks, including the two inventory variants
/// that equip the original 4100/4101 player skills. `3204010` consumes its
/// P1-accepted value, `1004043` resolves the tier-2 午夜派对 alias row (240)
/// and `5004041` the tier-1 PvE row (200). Only `5104011` still has no module
/// HP number.
pub fn player_authoritative_projectile(block_type: u32) -> bool {
    matches!(
        block_type,
        4100..=4102
            | 4_004_102
            | 1_004_100
            | 1_004_101
            | 3_204_020
            | 1_004_043
            | 5_004_041
            | 3_204_010
            | 5_104_011
    )
}

/// Projectile rows whose recovered data carries no module HP number. Their
/// bodies are server-authoritative, but a collision settles no HP until the
/// original value is recovered. `3204010` left this set after P1 accepted
/// 300 module/core damage, and `1004043`/`5004041` left it when the 午夜派对
/// alias rows recovered 240 and 200.
pub fn player_projectile_without_damage_value(block_type: u32) -> bool {
    matches!(block_type, 5_104_011)
}

/// Rows whose recovered metadata carries no blast radius. `geom.size` is the
/// emitter collider; the server must not turn it into an invented splash.
fn player_projectile_single_point(block_type: u32) -> bool {
    player_projectile_without_damage_value(block_type)
        || matches!(block_type, 3_204_010 | 1_004_043 | 5_004_041)
}

/// `1004043`/`5004041` name only `persist_*` in `start_action`; the native
/// body is the `emit_<type_id>` row. Other persist rows keep their previous
/// behavior.
pub fn player_projectile_emit_fallback(block_type: u32) -> bool {
    matches!(block_type, 1_004_043 | 5_004_041)
}

pub(crate) fn player_emitter_for_member(
    player: u64,
    catalog: &CombatCatalog,
    weapon: &crate::arena::combat::EquippedWeapon,
    barrel: Option<&crate::arena::combat::BarrelSnapshot>,
    block: &crate::trial_messages::BlueprintBlock,
    snapshot: ClientSnapshot,
    authoritative: bool,
) -> Option<([f32; 3], [f32; 3], Vec<u8>)> {
    let server_block_center = if authoritative {
        <[i16; 3]>::try_from(block.position.as_slice())
            .ok()
            .map(crate::arena::combat::grid_position_key)
            .map(|key| block_world_position(snapshot, key))
    } else {
        None
    };
    barrel
        .filter(|_| !authoritative || server_block_center.is_some())
        .and_then(|barrel| {
            player_emitter_launch(player, catalog, weapon, barrel, server_block_center)
        })
}

/// Game3040 supplies the shoot direction. For authoritative rounds the
/// position is the server's equipped-block center; the exact animated muzzle
/// socket offset is not available in the room blueprint.
pub(crate) fn player_emitter_launch(
    player: u64,
    catalog: &CombatCatalog,
    weapon: &crate::arena::combat::EquippedWeapon,
    barrel: &crate::arena::combat::BarrelSnapshot,
    server_block_center: Option<[f32; 3]>,
) -> Option<([f32; 3], [f32; 3], Vec<u8>)> {
    let action = catalog.emitter_action_id_for(&weapon.config)?;
    let emitter = catalog.attack_emitter(&weapon.config)?;
    let speed = weapon
        .config
        .muzzle_velocity
        .or(emitter.force)
        .filter(|speed| speed.is_finite() && *speed > 0.0)?;
    let index = usize::try_from(barrel.selected).unwrap_or(0);
    let reported_position = *barrel.positions.get(index)?;
    let position = server_block_center.unwrap_or(reported_position);
    let direction = *barrel.directions.get(index)?;
    let length = direction
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    if !length.is_finite()
        || length == 0.0
        || !reported_position.iter().all(|value| value.is_finite())
        || !position.iter().all(|value| value.is_finite())
    {
        return None;
    }
    let direction = direction.map(|value| value / length);
    let position = std::array::from_fn(|axis| position[axis] + direction[axis] * 5.0);
    let impulse = direction.map(|value| value * speed * 10.0);
    let frame = crate::arena_messages::projectile_fire(
        player,
        weapon.weapon_type_id,
        action,
        weapon.block_guid,
        position,
        impulse,
    )
    .ok()?;
    Some((position, direction, frame))
}

/// Rotation that points local +Z along the validated barrel direction.
/// The no-roll yaw/pitch form matches all 27 recovered 4100 observations.
pub(crate) fn player_emitter_rotation(direction: [f32; 3]) -> [f32; 4] {
    let yaw = direction[0].atan2(direction[2]);
    let pitch = -direction[1].clamp(-1.0, 1.0).asin();
    let (sy, cy) = (yaw * 0.5).sin_cos();
    let (sx, cx) = (pitch * 0.5).sin_cos();
    [cy * sx, sy * cx, -sy * sx, cy * cx]
}

/// Scene.create_emitter reads only this optional key from the decoded map.
/// Do not fabricate the other action-specific fields observed in a full trace.
pub(crate) fn player_emitter_extra(button_aggregate: Option<bool>) -> Vec<u8> {
    match button_aggregate {
        Some(value) => {
            let mut out = vec![0x81, 0xb0];
            out.extend_from_slice(b"button_aggregate");
            out.push(if value { 0xc3 } else { 0xc2 });
            out
        }
        None => vec![0x80],
    }
}

/// The native scene indexes the emitter skill and action independently.
/// In particular, inventory block 4102 resolves to skill 4004102.
pub(crate) fn player_emitter_visual<'a>(
    authoritative: bool,
    catalog: &'a CombatCatalog,
    block: &crate::trial_messages::BlueprintBlock,
    plan: &crate::trial_messages::BlueprintData,
    weapon: &'a crate::arena::combat::EquippedWeapon,
    request: &crate::arena::combat::CombatRequest,
    frame_cnt: u32,
) -> Option<PlayerEmitterVisual<'a>> {
    let projectile_body = matches!(
        weapon.config.component(),
        Some("skill_bomb_projector" | "skill_bomb_drone")
    ) || weapon.config.weapon_component.as_deref()
        == Some("weapon_projectile");
    if !authoritative || !projectile_body {
        return None;
    }
    let action_id = catalog.emitter_action_id_for(&weapon.config)?.as_bytes();
    let skin_type = <[i16; 3]>::try_from(block.position.as_slice())
        .ok()
        .map(crate::arena::combat::grid_position_key)
        .and_then(|key| {
            plan.skin_plans
                .iter()
                .find(|skin| skin.block_hash_list.contains(&key))
        })
        .map_or(0, |skin| skin.skin_type);
    let button_aggregate = match request {
        crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } => extra_kwargs
            .get("button_aggregate")
            .and_then(serde_json::Value::as_bool),
        _ => None,
    };
    Some(PlayerEmitterVisual {
        action_id,
        frame_cnt,
        skin_type,
        button_aggregate,
    })
}

/// Fire one robot shot through the authoritative engine.
///
/// `aim` is the intent's aim *point*, so the launch direction is taken from the
/// barrel, exactly like the native 3040 report. Returns the spec that was used
/// so the caller can log the real row values.
pub fn fire_bot_munition(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    config: &SkillConfig,
    intent: BotFireIntent,
    block: u64,
    weapon_type: u32,
    position: [f32; 3],
    aim: [f32; 3],
) -> Result<MunitionSpec, &'static str> {
    let team = munition_team(room, intent.tank_guid);
    let direction = std::array::from_fn(|axis| aim[axis] - position[axis]);
    fire_munition(
        &mut room.munitions,
        catalog,
        config,
        intent,
        block,
        weapon_type,
        team,
        position,
        direction,
        None,
    )
}

/// Start an autonomous bomb-projector shot with its observer emitter frames.
///
/// A `None` frame pair means the same authoritative shot was started without
/// an emitter and the caller must announce it through the legacy Game1020.
pub(crate) fn fire_bot_munition_with_visual(
    room: &mut ArenaRoom,
    catalog: &CombatCatalog,
    config: &SkillConfig,
    intent: BotFireIntent,
    block: u64,
    weapon_type: u32,
    position: [f32; 3],
    aim: [f32; 3],
    frame_cnt: u32,
    skin_type: u32,
) -> Result<(MunitionSpec, Option<(Vec<u8>, Vec<u8>)>), &'static str> {
    let direction = std::array::from_fn::<_, 3, _>(|axis| aim[axis] - position[axis]);
    let length =
        (direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2])
            .sqrt();
    if weapon_type != 1_004_100
        || config.component() != Some("skill_bomb_projector")
        || config.weapon_component.as_deref() != Some("weapon_projectile")
        || config.emitter_action_id() != Some("emit_1004100")
        || !length.is_finite()
        || length <= 1.0e-6
        || !position.iter().all(|value| value.is_finite())
    {
        return fire_bot_munition(
            room,
            catalog,
            config,
            intent,
            block,
            weapon_type,
            position,
            aim,
        )
        .map(|spec| (spec, None));
    }

    let normalized = direction.map(|value| value * (1.0 / length));
    let rotation = player_emitter_rotation(normalized);
    let guid = crate::world::next_entity_guid();
    let extra = player_emitter_extra(None);
    let create = crate::arena_messages::create_emitter(&crate::arena_messages::EmitterCreate {
        guid,
        owner_id: intent.tank_guid,
        weapon_id: block,
        weapon_type,
        skin_type,
        action_type_id: b"emit_1004100",
        combat_type: -1,
        pos: position,
        rot: rotation,
        extra_args: &extra,
    });
    let Ok(create) = create else {
        return fire_bot_munition(
            room,
            catalog,
            config,
            intent,
            block,
            weapon_type,
            position,
            aim,
        )
        .map(|spec| (spec, None));
    };
    let visual = MunitionVisual {
        guid,
        rotation,
        frame_cnt,
        ticks_since_update: 0,
        skin_type,
    };
    let team = munition_team(room, intent.tank_guid);
    let spec = fire_munition(
        &mut room.munitions,
        catalog,
        config,
        intent,
        block,
        weapon_type,
        team,
        position,
        direction,
        Some(visual),
    )?;
    let pose = ClientSnapshot {
        frame_cnt,
        pos: position,
        rotation,
        velocity: normalized.map(|value| value * spec.speed),
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    Ok((
        spec,
        Some((create, crate::arena_messages::physics_full(guid, &pose))),
    ))
}

/// Start a player's accepted shot in the same room-owned world as bot shots.
/// The caller provides the selected, validated 3040 barrel and the equipped
/// weapon selected by the 3041 handler. No client hit report creates a shot.
pub(crate) fn fire_player_munition(
    munitions: &mut RoomMunitions,
    catalog: &CombatCatalog,
    weapon: &crate::arena::combat::EquippedWeapon,
    owner: u64,
    team: Option<u8>,
    position: [f32; 3],
    direction: [f32; 3],
    visual: Option<PlayerEmitterVisual<'_>>,
) -> Result<Option<(Vec<u8>, Vec<u8>)>, &'static str> {
    let aim = std::array::from_fn::<_, 3, _>(|axis| position[axis] + direction[axis]);
    let intent = BotFireIntent {
        shot_id: crate::bot_ai::ShotId(0),
        tank_guid: owner,
        block_guid: weapon.block_guid,
        target_guid: 0,
        aim_point: crate::bot_ai::Vec3::new(aim[0], aim[1], aim[2]),
    };
    let rotation = player_emitter_rotation(direction);
    let engine_visual = visual.map(|visual| MunitionVisual {
        guid: crate::world::next_entity_guid(),
        rotation,
        frame_cnt: visual.frame_cnt,
        ticks_since_update: 0,
        skin_type: visual.skin_type,
    });
    let visual_guid = engine_visual.map(|visual| visual.guid);
    let spec = fire_munition(
        munitions,
        catalog,
        &weapon.config,
        intent,
        weapon.block_guid,
        weapon.weapon_type_id,
        munition_team_key(owner, team),
        position,
        direction,
        engine_visual,
    )?;
    let (Some(visual), Some(guid)) = (visual, visual_guid) else {
        return Ok(None);
    };
    let extra = player_emitter_extra(visual.button_aggregate);
    let create = crate::arena_messages::create_emitter(&crate::arena_messages::EmitterCreate {
        guid,
        owner_id: owner,
        weapon_id: weapon.block_guid,
        weapon_type: weapon.weapon_type_id,
        skin_type: visual.skin_type,
        action_type_id: visual.action_id,
        combat_type: -1,
        pos: position,
        rot: rotation,
        extra_args: &extra,
    })
    .expect("the validated emitter action and bounded extra args fit the frame");
    let pose = ClientSnapshot {
        frame_cnt: visual.frame_cnt,
        pos: position,
        rotation,
        velocity: direction.map(|value| value * spec.speed),
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    Ok(Some((
        create,
        crate::arena_messages::physics_full(guid, &pose),
    )))
}

fn fire_munition(
    munitions: &mut RoomMunitions,
    catalog: &CombatCatalog,
    config: &SkillConfig,
    intent: BotFireIntent,
    block: u64,
    weapon_type: u32,
    team: u32,
    position: [f32; 3],
    direction: [f32; 3],
    visual: Option<MunitionVisual>,
) -> Result<MunitionSpec, &'static str> {
    let spec = munition_spec(catalog, config)?;
    let owner = intent.tank_guid;
    let origin = MunitionOrigin {
        owner,
        team,
        weapon: u64::from(weapon_type),
        block,
    };
    let world = munitions.owners.entry(owner).or_default();
    let engine = world.engine.get_or_insert_with(|| {
        MunitionEngine::new(crate::arena::BOT_TICK_SECONDS).expect("fixed tick is positive")
    });
    let (id, _) = engine
        .fire(origin, spec, position, direction, None)
        .map_err(|_| "engine")?;
    let action = catalog
        .emitter_action_id_for(config)
        .and_then(|emitter| catalog.emitter_hit_action_id(emitter, weapon_type))
        .unwrap_or_else(|| format!("damage_{weapon_type}_0"));
    let grenade_blast = catalog.grenade_blast(action.as_bytes());
    world.shells.insert(
        id,
        MunitionShell {
            intent,
            weapon_type,
            damage: shell_damage(&spec),
            kind: spec.kind,
            blast_radius: spec.blast_radius,
            grenade_blast,
            block,
            visual,
        },
    );
    Ok(spec)
}

/// Team key for the munition scene. Unknown membership stays distinct from
/// every other tank so friendly-fire filtering matches the legacy path, which
/// only skipped a target when both teams were known and equal.
fn munition_team(room: &ArenaRoom, guid: u64) -> u32 {
    munition_team_key(guid, room.combat_teams.get(&guid).copied())
}

fn munition_team_key(guid: u64, team: Option<u8>) -> u32 {
    team.map(u32::from).unwrap_or(u32::MAX - (guid as u32))
}

/// Nearest live enemy tank centre for a bomb drone, within the recovered
/// `max_distance`. The collider list already filters dead, dismantled and
/// non-combat tanks.
fn nearest_bomb_drone_target(
    tanks: &[TankColliders],
    owner: u64,
    team: u32,
    point: [f32; 3],
    max_distance: f32,
) -> Option<[f32; 3]> {
    let limit = if max_distance > 0.0 {
        max_distance * max_distance
    } else {
        f32::INFINITY
    };
    tanks
        .iter()
        .filter(|tank| tank.player != owner && tank.team != team)
        .map(|tank| {
            let distance = (0..3)
                .map(|axis| {
                    let delta = tank.position[axis] - point[axis];
                    delta * delta
                })
                .sum::<f32>();
            (distance, tank.position)
        })
        .filter(|(distance, _)| *distance <= limit)
        .min_by(|(left, _), (right, _)| left.total_cmp(right))
        .map(|(_, position)| position)
}

/// World-space tank colliders for the engine, carrying the same grid-key block
/// identity the hit settlement already uses.
pub(crate) fn munition_tanks(room: &ArenaRoom) -> Vec<TankColliders> {
    let alive = |guid: u64| {
        room.infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
    };
    let mut out = Vec::new();
    let mut push = |guid: u64,
                    eligible: bool,
                    snapshot: ClientSnapshot,
                    health: &BTreeMap<u32, BlockHealth>| {
        if !eligible {
            return;
        }
        let blocks: Vec<(u64, [f32; 3], [f32; 3])> = health
            .iter()
            .filter(|(_, block)| block.hp > 0)
            .map(|(key, _)| {
                let grid = decode_grid_position_key(*key);
                (
                    u64::from(*key),
                    [
                        f32::from(grid[0]) * BLOCK_SIZE,
                        f32::from(grid[1]) * BLOCK_SIZE,
                        f32::from(grid[2]) * BLOCK_SIZE,
                    ],
                    [BLOCK_SIZE * 0.5; 3],
                )
            })
            .collect();
        if blocks.is_empty() {
            return;
        }
        out.push(TankColliders::from_local(
            guid,
            munition_team(room, guid),
            snapshot.pos,
            snapshot.rotation,
            &blocks,
        ));
    };
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        let eligible = member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
            && alive(guid)
            && room.combat_alive.get(&guid) != Some(&false);
        push(guid, eligible, member.snapshot, &member.health);
    }
    for guid in room.bots.guids() {
        let (Some(actor), Some(health)) = (room.bots.actor(guid), room.bots.health(guid)) else {
            continue;
        };
        let eligible =
            actor.is_alive() && alive(guid) && room.combat_alive.get(&guid) != Some(&false);
        push(guid, eligible, actor.snapshot(), health);
    }
    out
}

pub(crate) fn advance_munitions_with_controlled_vehicles(
    room: &mut ArenaRoom,
    geometry: &crate::arena_geometry::ArenaGeometry,
    controlled: Vec<TankColliders>,
) -> Vec<(BotShellHit, Option<(u64, u32)>)> {
    tracker::advance(room);
    mortar::advance(room);
    if room.munitions.owners.is_empty() {
        return Vec::new();
    }
    let Some(mesh) = room.munitions.ensure_mesh(geometry) else {
        return Vec::new();
    };
    let tanks = Arc::new(munition_tanks(room));
    let collision_tanks = if controlled.is_empty() {
        Arc::clone(&tanks)
    } else {
        Arc::new(tanks.iter().cloned().chain(controlled).collect())
    };
    let mut events = Vec::new();
    let mut observer_frames = Vec::new();
    for (owner, world) in room.munitions.owners.iter_mut() {
        let Some(engine) = world.engine.as_mut() else {
            continue;
        };
        engine.guide_bomb_drones(|origin, point, range| {
            nearest_bomb_drone_target(tanks.as_slice(), origin.owner, origin.team, point, range)
        });
        let mut scene = MunitionScene::from_shared(Arc::clone(&mesh));
        scene.set_shared_tanks(Arc::clone(&collision_tanks));
        scene.ignore_player(Some(*owner));
        for event in engine.step(&scene) {
            events.push((*owner, event));
        }
        for snapshot in engine.snapshots() {
            let Some(shell) = world.shells.get_mut(&snapshot.id) else {
                continue;
            };
            let is_tracker = tracker::is_tracker_weapon(shell.weapon_type);
            let Some(visual) = shell.visual.as_mut() else {
                continue;
            };
            visual.frame_cnt = visual.frame_cnt.wrapping_add(1);
            visual.ticks_since_update += 1;
            let interval = if is_tracker { 1 } else { 3 };
            if visual.ticks_since_update == interval {
                if is_tracker {
                    let speed = snapshot.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
                    if speed.is_finite() && speed > 0.0 {
                        visual.rotation =
                            player_emitter_rotation(snapshot.velocity.map(|v| v / speed));
                    }
                }
                let pose = ClientSnapshot {
                    frame_cnt: visual.frame_cnt,
                    pos: snapshot.position,
                    rotation: visual.rotation,
                    velocity: snapshot.velocity,
                    angular_velocity: [0.0; 3],
                    grounded: 0,
                    in_contact: 0,
                };
                observer_frames.push((
                    lifecycle_recipient(*owner, shell.weapon_type),
                    crate::arena_messages::physics_interval(visual.guid, &pose, interval),
                ));
                visual.ticks_since_update = 0;
            }
        }
    }
    let mut complete = Vec::new();
    let mut frames = Vec::new();
    for (owner, event) in events {
        match event {
            MunitionEvent::Collision {
                id,
                point,
                normal,
                target,
                ..
            } => {
                let Some(shell) = take_shell(&mut room.munitions, owner, id) else {
                    continue;
                };
                if tracker::is_tracker_weapon(shell.weapon_type) {
                    if let Some(visual) = shell.visual {
                        for body in
                            tracker::impact_actions(owner, &shell, visual, point, normal, target)
                                .expect("the bounded tracker impact actions fit the frame")
                        {
                            observer_frames.push((0, body));
                        }
                    }
                    queue_emitter_delete(
                        owner,
                        &shell,
                        EmitterDestroyReason::Hit,
                        &mut observer_frames,
                    );
                    if let Some(target) = target {
                        complete
                            .push((shell.hit(point), Some((target.player, target.block as u32))));
                    }
                    continue;
                }
                if let Some(visual) = shell.visual
                    && shell.kind == MunitionKind::Grenade
                {
                    let impact = crate::arena_messages::BombProjectorImpact {
                        attacker: owner,
                        block: shell.block,
                        emitter: visual.guid,
                        weapon_type: shell.weapon_type,
                        skin_type: visual.skin_type,
                        point,
                        normal,
                        target: target.map(|target| (target.player, target.block as u32)),
                    };
                    for body in crate::arena_messages::bomb_projector_impact_actions(&impact)
                        .expect("the bounded impact actions fit the frame")
                    {
                        observer_frames.push((owner, body));
                    }
                }
                if shell.kind == MunitionKind::BombDrone
                    && let Ok(frame) = encode_bomb_drone_explode(shell.block, point)
                {
                    frames.push(frame);
                }
                queue_emitter_delete(
                    owner,
                    &shell,
                    EmitterDestroyReason::Hit,
                    &mut observer_frames,
                );
                match target {
                    Some(_) if shell.damage == 0 => {
                        // The recovered hit action for this row names no module
                        // HP. The body still ends on the real collision, but no
                        // zero-damage Game301 is queued.
                    }
                    Some(target) => complete
                        .push((shell.hit(point), Some((target.player, target.block as u32)))),
                    None => {
                        // A wall/ground hit has no block to settle. Only a
                        // catalog-confirmed grenade builds one radial
                        // settlement from the real impact point. Other bodies
                        // keep their previous engine-envelope behavior.
                        let mut settled = false;
                        if let Some(blast) = shell.grenade_blast {
                            for hit in grenade_targets(room, owner, point, blast.radius, None) {
                                let damage = blast.damage_at(shell.damage, hit.distance);
                                complete.push((
                                    shell.blast_hit(point, damage),
                                    Some((hit.target, hit.block_hash)),
                                ));
                                settled = true;
                            }
                        } else if shell.blast_radius > 0.0 {
                            for hit in grenade_targets(room, owner, point, shell.blast_radius, None)
                            {
                                complete
                                    .push((shell.hit(point), Some((hit.target, hit.block_hash))));
                                settled = true;
                            }
                        }
                        if !settled {
                            complete.push((shell.hit(point), None));
                        }
                    }
                }
            }
            MunitionEvent::Exploded {
                id,
                point,
                blast_radius,
                ..
            } => {
                let Some(shell) = take_shell(&mut room.munitions, owner, id) else {
                    continue;
                };
                queue_emitter_delete(
                    owner,
                    &shell,
                    EmitterDestroyReason::SelfBomb,
                    &mut observer_frames,
                );
                match shell.kind {
                    MunitionKind::Mine => {
                        if let Ok(frame) = encode_mine_explode(shell.block) {
                            frames.push(frame);
                        }
                    }
                    MunitionKind::BombDrone => {
                        if let Ok(frame) = encode_bomb_drone_explode(shell.block, point) {
                            frames.push(frame);
                        }
                    }
                    _ => {}
                }
                if blast_radius <= 0.0 {
                    continue;
                }
                for hit in grenade_targets(room, owner, point, blast_radius, None) {
                    complete.push((shell.hit(point), Some((hit.target, hit.block_hash))));
                }
            }
            MunitionEvent::OutOfRange { id, point, .. }
            | MunitionEvent::Expired { id, point, .. } => {
                if let Some(shell) = take_shell(&mut room.munitions, owner, id) {
                    queue_emitter_delete(
                        owner,
                        &shell,
                        EmitterDestroyReason::Removed,
                        &mut observer_frames,
                    );
                    if !tracker::is_tracker_weapon(shell.weapon_type) {
                        complete.push((shell.hit(point), None));
                    }
                }
            }
            MunitionEvent::Landed { id, .. } => {
                tracker::land(&mut room.munitions, owner, id, &mut observer_frames);
            }
            _ => {}
        }
    }
    room.munitions.frames.extend(frames);
    room.munitions.observer_frames.extend(observer_frames);
    room.munitions.owners.retain(|_, world| {
        world
            .engine
            .as_ref()
            .is_some_and(|engine| engine.live_count() > 0)
    });
    complete
}

fn queue_emitter_delete(
    owner: u64,
    shell: &MunitionShell,
    reason: EmitterDestroyReason,
    observer_frames: &mut Vec<(u64, Vec<u8>)>,
) {
    if let Some(visual) = shell.visual {
        observer_frames.push((
            lifecycle_recipient(owner, shell.weapon_type),
            crate::arena_messages::delete_emitter(visual.guid, shell.weapon_type, reason),
        ));
    }
}

/// Tracker, mortar and player grenade bodies are server-owned for every peer,
/// including the firing player. Other player-launched projectiles retain the
/// native local owner copy and suppress the mirrored lifecycle from the owner.
fn lifecycle_recipient(owner: u64, weapon_type: u32) -> u64 {
    if tracker::is_tracker_weapon(weapon_type)
        || mortar::is_mortar_weapon(weapon_type)
        || player_authoritative_projectile(weapon_type)
    {
        0
    } else {
        owner
    }
}

fn take_shell(
    munitions: &mut RoomMunitions,
    owner: u64,
    id: crate::munitions::MunitionId,
) -> Option<MunitionShell> {
    munitions.owners.get_mut(&owner)?.shells.remove(&id)
}

/// Game3030 launch facts. `weapon` is the reported `weapon_type`, `damage`
/// comes from the launcher block's recovered weapon row, `launcher` is the
/// block GUID that owns the projectile. The remaining fields are the native
/// spawn report verbatim: they are exactly what Game1037 `c_missile_fire`
/// hands to `bullet_missile.on_missile_fire` on every observer.
#[derive(Clone, Debug, PartialEq)]
pub struct MissileLaunch {
    pub weapon: u32,
    pub launcher: u64,
    pub damage: u16,
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub action: Vec<u8>,
    pub action_obj: Vec<u8>,
}

/// First Game1031/3031 sample of one launch: the moment the client-generated
/// bullet id becomes known, so observers can create the missile entity.
#[derive(Clone, Debug, PartialEq)]
pub struct MissileStart {
    pub owner: u64,
    pub bullet_id: u64,
    pub launch: MissileLaunch,
    pub rot: [f32; 4],
}

/// One Game3032 explosion, already resolved to the flight sample that preceded
/// it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MissileBlast {
    pub owner: u64,
    pub weapon: u32,
    pub launcher: u64,
    pub damage: u16,
    pub position: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
struct MissileTrack {
    owner: u64,
    weapon: u32,
    launcher: u64,
    damage: u16,
    pos: [f32; 3],
    rot: [f32; 4],
    action: Vec<u8>,
    action_obj: Vec<u8>,
}

#[derive(Default)]
pub struct VolleyLedger {
    next: u64,
    pending: BTreeMap<u64, Volley>,
    /// Game3030 launch that has not seen its first Game3031 yet, per owner.
    launches: BTreeMap<u64, MissileLaunch>,
    /// Game3031/3032 correlation keyed by the client-generated bullet id.
    missiles: BTreeMap<u64, MissileTrack>,
}

struct Volley {
    actor: u64,
    weapons: BTreeSet<u64>,
    targets: BTreeSet<u64>,
    consumed: BTreeSet<u64>,
    /// Server-side shot body issued with this volley, if any. Auto-gun shots
    /// get both a predicted body and a client witness; the ledger keeps the
    /// two from settling the same hit twice.
    shot: Option<u64>,
    /// True once one authority applied this shot's damage.
    shot_settled: bool,
}

impl VolleyLedger {
    pub fn issue(
        &mut self,
        actor: u64,
        weapons: BTreeSet<u64>,
        targets: BTreeSet<u64>,
        shot: Option<u64>,
    ) -> u64 {
        self.next = self
            .next
            .checked_add(1)
            .expect("room volley serial exhausted");
        self.pending.insert(
            self.next,
            Volley {
                actor,
                weapons,
                targets,
                consumed: BTreeSet::new(),
                shot,
                shot_settled: false,
            },
        );
        if self.pending.len() > RETAINED_VOLLEYS {
            self.pending.pop_first();
        }
        self.next
    }

    pub fn accepts(&self, serial: u64, actor: u64, weapon: u64, target: u64) -> bool {
        self.pending.get(&serial).is_some_and(|volley| {
            volley.actor == actor
                && volley.weapons.contains(&weapon)
                && volley.targets.contains(&target)
                && !volley.consumed.contains(&weapon)
                && !volley.shot_settled
        })
    }

    // Called only after a validated target block actually lost HP.
    pub fn consume(&mut self, serial: u64, weapon: u64) {
        if let Some(volley) = self.pending.get_mut(&serial) {
            volley.consumed.insert(weapon);
            volley.shot_settled = true;
        }
    }

    /// The server body for `actor`'s `shot` applied its damage; a later
    /// witness for the same shot is a replay. Shot ids are per robot, so the
    /// actor is part of the key.
    pub fn settle_shot(&mut self, actor: u64, shot: u64) {
        for volley in self.pending.values_mut() {
            if volley.actor == actor && volley.shot == Some(shot) {
                volley.shot_settled = true;
            }
        }
    }

    /// True when this shot was already settled by a witness or its body.
    pub fn shot_settled(&self, actor: u64, shot: u64) -> bool {
        self.pending
            .values()
            .any(|volley| volley.actor == actor && volley.shot == Some(shot) && volley.shot_settled)
    }

    // New life or departure cannot inherit any pending old-life hit.
    pub fn invalidate_life(&mut self, guid: u64) {
        self.pending.retain(|_, volley| {
            volley.targets.remove(&guid);
            volley.actor != guid
        });
        self.launches.remove(&guid);
        self.missiles.retain(|_, missile| missile.owner != guid);
    }

    /// Game3030: remember where this owner's missile left the launcher. The
    /// body has no bullet id, so it stays pending until the first Game3031.
    pub fn launch_missile(&mut self, owner: u64, launch: MissileLaunch) {
        self.launches.insert(owner, launch);
    }

    /// Game3031: bind the owner's pending launch to the bullet id the client
    /// uses and remember the newest flight sample. The first binding returns
    /// the launch facts so the caller can announce Game1037 to observers.
    pub fn track_missile(
        &mut self,
        owner: u64,
        bullet_id: u64,
        pos: [f32; 3],
        rot: [f32; 4],
    ) -> Option<MissileStart> {
        if let Some(track) = self.missiles.get_mut(&bullet_id) {
            if track.owner == owner {
                track.pos = pos;
                track.rot = rot;
            }
            return None;
        }
        let launch = self.launches.remove(&owner)?;
        let start = MissileStart {
            owner,
            bullet_id,
            rot,
            launch: MissileLaunch {
                pos,
                ..launch.clone()
            },
        };
        self.missiles.insert(
            bullet_id,
            MissileTrack {
                owner,
                weapon: launch.weapon,
                launcher: launch.launcher,
                damage: launch.damage,
                pos,
                rot,
                action: launch.action,
                action_obj: launch.action_obj,
            },
        );
        if self.missiles.len() > RETAINED_MISSILES {
            self.missiles.pop_first();
        }
        Some(start)
    }

    /// Retire only the bound missile. An unrelated or late Game3032 must leave
    /// the owner's next pending Game3030 intact.
    pub fn explode_missile(&mut self, owner: u64, bullet_id: u64) -> Option<MissileBlast> {
        if self.missiles.get(&bullet_id)?.owner != owner {
            return None;
        }
        let track = self.missiles.remove(&bullet_id)?;
        Some(MissileBlast {
            owner,
            weapon: track.weapon,
            launcher: track.launcher,
            damage: track.damage,
            position: track.pos,
        })
    }
}

pub fn marker(
    actor: u64,
    target: u64,
    target_block: u64,
    shield: u64,
    serial: u64,
    weapons: &BTreeSet<u64>,
) -> Result<Vec<u8>, crate::fields::FieldError> {
    let extra = rmpv::Value::Map(vec![
        ("serial".into(), serial.into()),
        (
            "weapons".into(),
            rmpv::Value::Array(weapons.iter().copied().map(Into::into).collect()),
        ),
        ("target_block".into(), target_block.into()),
        ("shield".into(), shield.into()),
    ]);
    let mut packed = Vec::new();
    rmpv::encode::write_value(&mut packed, &extra).expect("writing MsgPack to Vec cannot fail");
    let mut out = crate::wire::encode_message_id(1038).expect("native message ID");
    out.extend(crate::fields::encode_string(MARKER)?);
    for value in [actor, 0, 0, target] {
        out.extend(crate::fields::encode_u64(value));
    }
    out.extend(crate::fields::encode_u32(0));
    out.extend(crate::fields::encode_bytes(&packed)?);
    out.extend(crate::fields::encode_bytes(&[0x80])?);
    Ok(out)
}

pub fn serial_from_extra(bytes: &[u8]) -> Option<u64> {
    let value = crate::arena::combat::unpack_message(bytes).ok()?;
    value
        .as_map()?
        .iter()
        .find(|(key, _)| key.as_str() == Some(EXTRA_KEY))?
        .1
        .as_u64()
}

/// One tank the blast reaches, with the block nearest the explosion point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlastHit {
    pub target: u64,
    pub block_hash: u32,
    pub distance: f32,
}

fn quaternion_rotate(rotation: [f32; 4], value: [f32; 3]) -> [f32; 3] {
    let norm = rotation.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        return value;
    }
    let w = rotation[3] / norm;
    let axis = [rotation[0] / norm, rotation[1] / norm, rotation[2] / norm];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let t = cross(axis, value).map(|v| 2.0 * v);
    let tx = cross(axis, t);
    [
        value[0] + w * t[0] + tx[0],
        value[1] + w * t[1] + tx[1],
        value[2] + w * t[2] + tx[2],
    ]
}

/// World position of one native grid block under the tank's reported pose.
/// The same grid/scale/rotation rule as the missile envelope above.
pub fn block_world_position(snapshot: ClientSnapshot, block_hash: u32) -> [f32; 3] {
    let grid = decode_grid_position_key(block_hash);
    let local = [
        f32::from(grid[0]) * BLOCK_SIZE,
        f32::from(grid[1]) * BLOCK_SIZE,
        f32::from(grid[2]) * BLOCK_SIZE,
    ];
    let rotated = quaternion_rotate(snapshot.rotation, local);
    [
        rotated[0] + snapshot.pos[0],
        rotated[1] + snapshot.pos[1],
        rotated[2] + snapshot.pos[2],
    ]
}

fn block_distance(snapshot: ClientSnapshot, block_hash: u32, point: [f32; 3]) -> f32 {
    let world = block_world_position(snapshot, block_hash);
    ((world[0] - point[0]).powi(2) + (world[1] - point[1]).powi(2) + (world[2] - point[2]).powi(2))
        .sqrt()
}

/// Every live enemy block inside one recovered bomb-projector envelope. The
/// caller excludes the block already settled by the direct Game3020 hit, so a
/// shot never damages one module twice. Membership has no recovered team id;
/// apart from the firing tank itself, every live combatant is treated as an
/// enemy (the arena family is free-for-all).
pub fn grenade_targets(
    room: &ArenaRoom,
    owner: u64,
    position: [f32; 3],
    radius: f32,
    exclude: Option<(u64, u32)>,
) -> Vec<BlastHit> {
    let alive = |guid: u64| {
        room.infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive)
    };
    let mut hits = Vec::new();
    let mut seen = BTreeSet::new();
    for member in room.members.values() {
        let guid = member.player.id.get() as u64;
        if !member.entered
            || member.participation != Participation::Combat
            || member.dismantled
            || guid == owner
            || room.combat_alive.get(&guid) == Some(&false)
            || room
                .combat_teams
                .get(&guid)
                .zip(room.combat_teams.get(&owner))
                .is_some_and(|(a, b)| a == b)
            || !alive(guid)
        {
            continue;
        }
        for (block_hash, block) in &member.health {
            if block.hp == 0 || exclude == Some((guid, *block_hash)) {
                continue;
            }
            let distance = block_distance(member.snapshot, *block_hash, position);
            if distance.is_finite() && distance <= radius && seen.insert((guid, *block_hash)) {
                hits.push(BlastHit {
                    target: guid,
                    block_hash: *block_hash,
                    distance,
                });
            }
        }
    }
    for guid in room.bots.guids() {
        if guid == owner
            || !alive(guid)
            || room.combat_alive.get(&guid) == Some(&false)
            || room
                .combat_teams
                .get(&guid)
                .zip(room.combat_teams.get(&owner))
                .is_some_and(|(a, b)| a == b)
        {
            continue;
        }
        let Some(actor) = room.bots.actor(guid) else {
            continue;
        };
        if !actor.is_alive() {
            continue;
        }
        let Some(health) = room.bots.health(guid) else {
            continue;
        };
        let snapshot = actor.snapshot();
        for (block_hash, block) in health {
            if block.hp == 0 || exclude == Some((guid, *block_hash)) {
                continue;
            }
            let distance = block_distance(snapshot, *block_hash, position);
            if distance.is_finite() && distance <= radius && seen.insert((guid, *block_hash)) {
                hits.push(BlastHit {
                    target: guid,
                    block_hash: *block_hash,
                    distance,
                });
            }
        }
    }
    hits
}

pub(crate) fn resolve_missile_hits(
    room: &mut ArenaRoom,
    blast: &MissileBlast,
    position: [f32; 3],
    hits: impl IntoIterator<Item = BlastHit>,
    catalog: &CombatCatalog,
    break_core: bool,
) -> Vec<HitOutcome> {
    // The recovered damage rows are numbered (`damage_4050_0`); a plain
    // `damage_<type>` string resolves neither the blast lookup nor the
    // client's `drop_impulse` debris row. Use the real action id.
    let action_type = catalog
        .damage_action_id(blast.weapon)
        .map(|id| id.as_bytes().to_vec())
        .unwrap_or_else(|| format!("damage_{}", blast.weapon).into_bytes());
    let mut outcomes = Vec::new();
    for hit in hits {
        let ticket = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == hit.target)
            .map(|(ticket, _)| *ticket);
        let outcome = match ticket {
            Some(ticket) => room.resolve_member_hit(
                ticket,
                hit.block_hash,
                blast.damage,
                &action_type,
                blast.owner,
                position,
                break_core,
                catalog,
            ),
            None => room.resolve_bot_hit_from(
                blast.owner,
                hit.target,
                hit.block_hash,
                blast.damage,
                &action_type,
                break_core,
                catalog,
            ),
        };
        if let Some(outcome) = outcome {
            outcomes.push(outcome);
        }
    }
    outcomes
}


