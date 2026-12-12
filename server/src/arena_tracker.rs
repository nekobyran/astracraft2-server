//! The recovered `skill_tracker` emitter family (4120/4121/4004122) and its
//! room-owned follow-up shots.
//!
//! Native multi-target selection and complete volley size remain unconfirmed.
//! For a multi-target cast the private server sends one shot per selected
//! target and selects the closest aim direction; the existing turn rate is
//! also a private-server approximation.

use super::{MunitionShell, MunitionVisual, RoomMunitions, munition_team_key};
use crate::arena::combat::{
    BarrelSnapshot, CombatCatalog, CombatRequest, EquippedWeapon, grid_position_key,
};
use crate::arena::{ArenaRoom, MemberId, Participation};
use crate::client_gameplay::ClientSnapshot;
use crate::munitions::{MunitionEngine, MunitionKind, MunitionOrigin, MunitionSpec};
use crate::trial_messages::{BlueprintBlock, BlueprintData};

/// Equipped blocks whose recovered weapon row is a `skill_tracker` emitter.
///
/// `1004120` resolves to weapon 4120 and `4122` to the 4004122 alias. The
/// official site row `site2019.sh=10` and the 2023 player table both identify
/// `1004121` as the second 霜鸟 tier; the recovered damage profile supplies its
/// single-hit HP value.
pub(crate) fn is_tracker_block(block_type: u32) -> bool {
    matches!(block_type, 4120 | 4121 | 4122 | 1_004_120 | 1_004_121)
}

/// The weapon ids that carry a recovered `emit_*` tracker row.
pub(crate) fn is_tracker_weapon(weapon_type: u32) -> bool {
    matches!(weapon_type, 4120 | 4121 | 4_004_122 | 1_004_121)
}

pub(crate) enum TargetRequest {
    Other,
    Invalid,
    Single(u64),
}

/// Inspect the current 3041 only. Rejected and earlier requests are never used
/// as the source of a later projectile's target.
pub(crate) fn request_target(
    room: &ArenaRoom,
    ticket: MemberId,
    request: &CombatRequest,
) -> TargetRequest {
    let CombatRequest::Skill {
        block_guid,
        extra_kwargs,
        ..
    } = request
    else {
        return TargetRequest::Other;
    };
    let Some(shooter) = room.members.get(&ticket) else {
        return TargetRequest::Other;
    };
    let Some(block) = shooter
        .plan
        .plan
        .iter()
        .find(|block| block.id == *block_guid && is_tracker_block(block.block_type))
    else {
        return TargetRequest::Other;
    };
    let Some(list) = extra_kwargs
        .get("target_list")
        .and_then(serde_json::Value::as_array)
    else {
        return TargetRequest::Invalid;
    };
    // The 4120/4121/4004122 lock tasks permit at most three selected enemies.
    if list.is_empty() || list.len() > 3 {
        return TargetRequest::Invalid;
    }
    let owner = shooter.player.id.get() as u64;
    if room.has_spec_perm(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN) {
        return TargetRequest::Invalid;
    }
    let mut targets = Vec::with_capacity(list.len());
    for item in list {
        let Some(target) = item
            .as_u64()
            .filter(|target| *target != 0 && *target != owner)
        else {
            return TargetRequest::Invalid;
        };
        if targets.contains(&target) || !eligible_target(room, owner, target) {
            return TargetRequest::Invalid;
        }
        targets.push(target);
    }
    if targets.len() == 1 {
        TargetRequest::Single(targets[0])
    } else {
        let Some(aim) = shooter
            .barrels
            .get(block_guid)
            .and_then(|barrel| barrel.directions.first())
            .copied()
            .and_then(unit_vector)
        else {
            return TargetRequest::Invalid;
        };
        let Ok(grid) = <[i16; 3]>::try_from(block.position.as_slice()) else {
            return TargetRequest::Invalid;
        };
        let origin = super::block_world_position(shooter.snapshot, grid_position_key(grid));
        choose_target(room, owner, origin, aim, &targets)
            .map_or(TargetRequest::Invalid, TargetRequest::Single)
    }
}

fn unit_vector(value: [f32; 3]) -> Option<[f32; 3]> {
    let length = value.iter().map(|v| v * v).sum::<f32>().sqrt();
    (length.is_finite() && length > 0.0).then(|| value.map(|v| v / length))
}

/// Selection is an explicit private-server approximation: the saved native
/// volleys hit a non-first target close to the aim, but do not prove ranking.
fn choose_target(
    room: &ArenaRoom,
    owner: u64,
    origin: [f32; 3],
    aim: [f32; 3],
    targets: &[u64],
) -> Option<u64> {
    if !origin.iter().all(|value| value.is_finite()) {
        return None;
    }
    targets
        .iter()
        .filter_map(|&target| {
            if !eligible_target(room, owner, target) {
                return None;
            }
            let position = room
                .members
                .values()
                .find(|member| member.player.id.get() as u64 == target)
                .map(|member| member.snapshot.pos)
                .or_else(|| room.bots.actor(target).map(|actor| actor.snapshot().pos))?;
            let delta = std::array::from_fn::<_, 3, _>(|axis| position[axis] - origin[axis]);
            let distance = delta.iter().map(|v| v * v).sum::<f32>();
            let direction = unit_vector(delta)?;
            let alignment = (0..3).map(|axis| direction[axis] * aim[axis]).sum::<f32>();
            Some((target, alignment, distance))
        })
        .max_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| b.2.total_cmp(&a.2))
                .then_with(|| b.0.cmp(&a.0))
        })
        .map(|item| item.0)
}

fn eligible_target(room: &ArenaRoom, owner: u64, target: u64) -> bool {
    if room
        .combat_teams
        .get(&owner)
        .zip(room.combat_teams.get(&target))
        .is_some_and(|(owner_team, target_team)| owner_team == target_team)
        || room.combat_alive.get(&target) == Some(&false)
        || room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(target))
            .is_some_and(|entry| !entry.alive)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_LOCK_FREE)
        || room.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_INVISIBLE)
    {
        return false;
    }
    room.members.values().any(|member| {
        member.player.id.get() as u64 == target
            && member.entered
            && !member.dismantled
            && member.participation == Participation::Combat
    }) || room
        .bots
        .actor(target)
        .is_some_and(|actor| actor.is_alive())
}

fn vector(value: [f32; 3]) -> rmpv::Value {
    rmpv::Value::Map(vec![
        ("custom_packb_type".into(), "vector".into()),
        (
            "value".into(),
            rmpv::Value::Array(value.into_iter().map(|v| f64::from(v).into()).collect()),
        ),
    ])
}

fn pack(fields: Vec<(rmpv::Value, rmpv::Value)>) -> Vec<u8> {
    let mut out = Vec::new();
    rmpv::encode::write_value(&mut out, &rmpv::Value::Map(fields))
        .expect("writing MsgPack to Vec cannot fail");
    out
}

#[derive(Clone)]
pub(crate) struct PreparedTracker {
    owner: u64,
    target: u64,
    targets: Vec<u64>,
    block: u64,
    block_type: u32,
    weapon_type: u32,
    grid_hash: u32,
    position: [f32; 3],
    aim: [f32; 3],
    direction: [f32; 3],
    rotation: [f32; 4],
    skin_type: u32,
    frame_cnt: u32,
    interval_ticks: u32,
    button_aggregate: Option<bool>,
    skill_id: Option<u64>,
    spec: MunitionSpec,
    extra: Vec<u8>,
}

fn extra_args(
    hash: u32,
    block_type: u32,
    weapon_type: u32,
    skin: u32,
    block_pos: [f32; 3],
    aim: [f32; 3],
    targets: &[u64],
    button: Option<bool>,
    skill_id: Option<u64>,
) -> Vec<u8> {
    let mut fields = vec![
        ("barrel_idx".into(), 0_u32.into()),
        ("block_type".into(), block_type.into()),
        ("weapon_type".into(), weapon_type.into()),
        ("weapon_hash".into(), hash.into()),
        ("skin_type".into(), skin.into()),
        ("pos".into(), vector(block_pos)),
        ("weapon_pos".into(), vector(block_pos)),
        ("shoot_dir".into(), vector(aim)),
        (
            "target_list".into(),
            rmpv::Value::Array(targets.iter().copied().map(Into::into).collect()),
        ),
    ];
    if let Some(value) = button {
        fields.push(("button_aggregate".into(), value.into()));
    }
    if let Some(id) = skill_id {
        fields.push(("skill_id".into(), id.into()));
    }
    pack(fields)
}

/// The 3040 position is a fake-aim socket. As for 410x, the owned service uses
/// the current block centre plus a small forward offset until the animated
/// model socket can be correlated with an upstream frame.
pub(crate) fn prepare(
    catalog: &CombatCatalog,
    weapon: &EquippedWeapon,
    barrel: Option<&BarrelSnapshot>,
    block: &BlueprintBlock,
    plan: &BlueprintData,
    snapshot: ClientSnapshot,
    request: &CombatRequest,
    owner: u64,
    target: u64,
) -> Option<PreparedTracker> {
    let weapon_type = weapon.weapon_type_id;
    if !is_tracker_block(block.block_type)
        || !is_tracker_weapon(weapon_type)
        || weapon.config.component() != Some("skill_tracker")
        || weapon.config.weapon_component.as_deref() != Some("weapon_tracker")
    {
        return None;
    }
    let damage = weapon.config.damage.filter(|damage| *damage > 0)?;
    let action_id = format!("emit_{weapon_type}");
    let row = catalog.actions.get(&action_id)?;
    if row.get("template")?.as_str()? != "emit"
        || row.get("client_perform")?.as_u64()? != 0
        || row.get("sync_prediction")?.as_u64()? != 1
    {
        return None;
    }
    let number = |name: &str| -> Option<f32> {
        let value = row.get(name)?.as_f64()? as f32;
        value.is_finite().then_some(value)
    };
    let force = number("force")?;
    let up_force = number("up_force")?;
    let gravity = number("custom_gravity")?;
    let max_range = number("max_distance")?;
    let lifetime = number("lasting_time")?;
    if force <= 0.0 || gravity < 0.0 || max_range <= 0.0 || lifetime <= 0.0 {
        return None;
    }
    let barrel = barrel?;
    if !matches!(barrel.selected, -1 | 0) {
        return None;
    }
    let reported_position = *barrel.positions.first()?;
    let raw_direction = *barrel.directions.first()?;
    let length = raw_direction.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !reported_position.iter().all(|v| v.is_finite()) || !length.is_finite() || length <= 0.0 {
        return None;
    }
    let aim = raw_direction.map(|v| v / length);
    let grid = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
    let hash = grid_position_key(grid);
    let block_pos = super::block_world_position(snapshot, hash);
    if !block_pos.iter().all(|v| v.is_finite()) {
        return None;
    }
    let position = std::array::from_fn(|axis| block_pos[axis] + aim[axis] * 5.0);
    let velocity = [force * aim[0], force * aim[1] + up_force, force * aim[2]];
    let velocity_length = velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !velocity_length.is_finite() || velocity_length <= 0.0 {
        return None;
    }
    let direction = velocity.map(|v| v / velocity_length);
    let skin_type = plan
        .skin_plans
        .iter()
        .find(|skin| skin.block_hash_list.contains(&hash))
        .map_or(0, |skin| skin.skin_type);
    let CombatRequest::Skill { extra_kwargs, .. } = request else {
        return None;
    };
    let targets = extra_kwargs
        .get("target_list")?
        .as_array()?
        .iter()
        .map(serde_json::Value::as_u64)
        .collect::<Option<Vec<_>>>()?;
    if targets.is_empty() || targets.len() > 3 || !targets.contains(&target) {
        return None;
    }
    let button_aggregate = extra_kwargs
        .get("button_aggregate")
        .and_then(serde_json::Value::as_bool);
    let interval_ticks = if targets.len() > 1 {
        let interval = weapon.config.interval?;
        let duration = weapon.config.persist_time?;
        if !interval.is_finite()
            || interval <= 0.0
            || !duration.is_finite()
            || interval * (targets.len() - 1) as f32 >= duration
        {
            return None;
        }
        (interval / crate::arena::BOT_TICK_SECONDS).round().max(1.0) as u32
    } else {
        0
    };
    let skill_id = (targets.len() > 1).then(crate::world::next_entity_guid);
    let extra = extra_args(
        hash,
        block.block_type,
        weapon_type,
        skin_type,
        block_pos,
        aim,
        &targets,
        button_aggregate,
        skill_id,
    );
    Some(PreparedTracker {
        owner,
        target,
        targets,
        block: weapon.block_guid,
        block_type: block.block_type,
        weapon_type,
        grid_hash: hash,
        position,
        aim,
        direction,
        rotation: super::player_emitter_rotation(aim),
        skin_type,
        frame_cnt: snapshot.frame_cnt,
        interval_ticks,
        button_aggregate,
        skill_id,
        spec: MunitionSpec {
            kind: MunitionKind::Missile,
            damage: f32::from(damage),
            // The seven observed first speeds are near 1500; force scaling is
            // an approximation. Upward force improves the observed direction.
            speed: velocity_length * 10.0,
            gravity,
            max_range,
            lifetime,
            // Native max_steering_v is a velocity, not an angular rate. The
            // existing engine needs a rate; this is a private approximation.
            turn_rate: std::f32::consts::PI,
            ..MunitionSpec::NONE
        },
        extra,
    })
}

#[derive(Default)]
pub(crate) struct PendingTrackers {
    volleys: Vec<PendingVolley>,
}

impl PendingTrackers {
    pub(super) fn is_empty(&self) -> bool {
        self.volleys.is_empty()
    }
}

struct PendingVolley {
    prepared: PreparedTracker,
    team: Option<u8>,
    remaining: usize,
    ticks_until_shot: u32,
}

/// Start the first projectile now and queue the observed multi-target cadence.
/// The number of shots and aim-based selection are private approximations;
/// the saved samples are consistent with them but do not prove a general rule.
pub(crate) fn fire(
    munitions: &mut RoomMunitions,
    prepared: PreparedTracker,
    team: Option<u8>,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), &'static str> {
    let remaining = prepared.targets.len().saturating_sub(1);
    let pending = (remaining > 0).then(|| PendingVolley {
        ticks_until_shot: prepared.interval_ticks,
        prepared: prepared.clone(),
        team,
        remaining,
    });
    let frames = fire_one(munitions, prepared, team)?;
    if let Some(pending) = pending {
        munitions.tracker_pending.volleys.push(pending);
    }
    Ok(frames)
}

/// Follow-up shots use the current firing tank position and currently living
/// selected targets. A vanished/destroyed shooter cannot launch a queued shot.
fn refresh_pending(room: &ArenaRoom, original: &PreparedTracker) -> Option<PreparedTracker> {
    let shooter = room
        .members
        .values()
        .find(|member| member.player.id.get() as u64 == original.owner)?;
    if !shooter.entered
        || shooter.dismantled
        || shooter.participation != Participation::Combat
        || room.combat_alive.get(&original.owner) == Some(&false)
        || room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(original.owner))
            .is_some_and(|entry| !entry.alive)
        || !shooter
            .plan
            .plan
            .iter()
            .any(|block| block.id == original.block && block.block_type == original.block_type)
        || shooter
            .health
            .get(&original.grid_hash)
            .is_none_or(|health| health.hp == 0)
    {
        return None;
    }
    let block_pos = super::block_world_position(shooter.snapshot, original.grid_hash);
    let target = choose_target(
        room,
        original.owner,
        block_pos,
        original.aim,
        &original.targets,
    )?;
    let mut next = original.clone();
    next.target = target;
    next.position = std::array::from_fn(|axis| block_pos[axis] + original.aim[axis] * 5.0);
    next.frame_cnt = shooter.snapshot.frame_cnt;
    next.extra = extra_args(
        original.grid_hash,
        original.block_type,
        original.weapon_type,
        original.skin_type,
        block_pos,
        original.aim,
        &original.targets,
        original.button_aggregate,
        original.skill_id,
    );
    Some(next)
}

/// Called once per room munition tick, including when all earlier shots have
/// already hit and the engine has no live projectiles.
pub(crate) fn advance(room: &mut ArenaRoom) {
    let pending = std::mem::take(&mut room.munitions.tracker_pending.volleys);
    for mut volley in pending {
        if volley.ticks_until_shot > 1 {
            volley.ticks_until_shot -= 1;
            room.munitions.tracker_pending.volleys.push(volley);
            continue;
        }
        let Some(prepared) = refresh_pending(room, &volley.prepared) else {
            continue;
        };
        match fire_one(&mut room.munitions, prepared, volley.team) {
            Ok((create, initial, muzzle)) => {
                room.munitions
                    .observer_frames
                    .extend([(0, create), (0, initial), (0, muzzle)]);
            }
            Err(error) => {
                eprintln!("tracker follow-up projectile rejected: {error}");
                continue;
            }
        }
        volley.remaining -= 1;
        if volley.remaining > 0 {
            volley.ticks_until_shot = volley.prepared.interval_ticks;
            room.munitions.tracker_pending.volleys.push(volley);
        }
    }
}

/// Start one scene-owned projectile; the engine itself settles it only once.
fn fire_one(
    munitions: &mut RoomMunitions,
    prepared: PreparedTracker,
    team: Option<u8>,
) -> Result<(Vec<u8>, Vec<u8>, Vec<u8>), &'static str> {
    let guid = crate::world::next_entity_guid();
    let visual = MunitionVisual {
        guid,
        rotation: prepared.rotation,
        frame_cnt: prepared.frame_cnt,
        ticks_since_update: 0,
        skin_type: prepared.skin_type,
    };
    let action_id = format!("emit_{}", prepared.weapon_type);
    let create = crate::arena_messages::create_emitter(&crate::arena_messages::EmitterCreate {
        guid,
        owner_id: prepared.owner,
        weapon_id: prepared.block,
        weapon_type: prepared.weapon_type,
        skin_type: prepared.skin_type,
        action_type_id: action_id.as_bytes(),
        combat_type: -1,
        pos: prepared.position,
        rot: prepared.rotation,
        extra_args: &prepared.extra,
    })
    .map_err(|_| "emitter")?;
    let muzzle = crate::arena_messages::combat_action(&crate::arena::combat::ActionRecord {
        action_type: b"sfx_412004".to_vec(),
        attacker: prepared.owner,
        block_guid: prepared.block,
        emit_guid: guid,
        target: 0,
        session: (guid % u64::from(u32::MAX)) as u32 + 1,
        extra_args: prepared.extra.clone(),
        // The client resolves the actual animated barrel position and
        // direction from the block GUID and barrel_idx in extra_args.
        data: pack(vec![("skin_type".into(), prepared.skin_type.into())]),
    })
    .map_err(|_| "muzzle")?;
    let origin = MunitionOrigin {
        owner: prepared.owner,
        team: munition_team_key(prepared.owner, team),
        weapon: u64::from(prepared.weapon_type),
        block: prepared.block,
    };
    let world = munitions.owners.entry(prepared.owner).or_default();
    let engine = world.engine.get_or_insert_with(|| {
        MunitionEngine::new(crate::arena::BOT_TICK_SECONDS).expect("fixed tick is positive")
    });
    let (id, _) = engine
        .fire(
            origin,
            prepared.spec,
            prepared.position,
            prepared.direction,
            Some(prepared.target),
        )
        .map_err(|_| "engine")?;
    let aim = std::array::from_fn::<_, 3, _>(|i| prepared.position[i] + prepared.direction[i]);
    world.shells.insert(
        id,
        MunitionShell {
            intent: crate::arena_bots::BotFireIntent {
                shot_id: crate::bot_ai::ShotId(0),
                tank_guid: prepared.owner,
                block_guid: prepared.block,
                target_guid: prepared.target,
                aim_point: crate::bot_ai::Vec3::new(aim[0], aim[1], aim[2]),
            },
            weapon_type: prepared.weapon_type,
            damage: prepared.spec.damage as u16,
            kind: MunitionKind::Missile,
            blast_radius: 0.0,
            grenade_blast: None,
            block: prepared.block,
            visual: Some(visual),
        },
    );
    let initial = ClientSnapshot {
        frame_cnt: prepared.frame_cnt,
        pos: prepared.position,
        rotation: prepared.rotation,
        velocity: prepared.direction.map(|v| v * prepared.spec.speed),
        angular_velocity: [0.0; 3],
        grounded: 0,
        in_contact: 0,
    };
    Ok((
        create,
        crate::arena_messages::physics_full(guid, &initial),
        muzzle,
    ))
}

/// The three catalogued presentation actions are emitted only after this
/// service's actual scene sweep reaches a collider. `emit_4120`, `emit_4121`
/// and `emit_4004122` all name the same `sfx_412003`/`sound_412001`/
/// `sfx_412005` impact trio, so only the reported `weapon_type` differs.
/// These actions do not settle HP or apply status; the room handles the
/// confirmed damage separately.
pub(super) fn impact_actions(
    owner: u64,
    shell: &MunitionShell,
    visual: MunitionVisual,
    point: [f32; 3],
    normal: [f32; 3],
    target: Option<crate::munitions::SweepTarget>,
) -> Result<[Vec<u8>; 3], crate::fields::FieldError> {
    let mut extra = vec![
        ("weapon_type".into(), shell.weapon_type.into()),
        ("skin_type".into(), visual.skin_type.into()),
        ("pos".into(), vector(point)),
        ("hit_pos".into(), vector(point)),
        ("hit_normal".into(), vector(normal)),
    ];
    if let Some(target) = target {
        extra.push(("tgt_block_hash".into(), (target.block as u32).into()));
    }
    let mut action = crate::arena::combat::ActionRecord {
        action_type: b"sfx_412003".to_vec(),
        attacker: owner,
        block_guid: shell.block,
        emit_guid: visual.guid,
        target: target.map_or(0, |target| target.player),
        session: (visual.guid % u64::from(u32::MAX)) as u32 + 1,
        extra_args: pack(extra),
        data: pack(vec![
            ("pos".into(), vector(point)),
            ("dir".into(), vector(normal)),
            ("skin_type".into(), visual.skin_type.into()),
        ]),
    };
    let hit_sfx = crate::arena_messages::combat_action(&action)?;
    action.action_type = b"sound_412001".to_vec();
    action.data = pack(vec![
        ("pos".into(), vector(point)),
        ("skin_type".into(), visual.skin_type.into()),
    ]);
    let sound = crate::arena_messages::combat_action(&action)?;
    action.action_type = b"sfx_412005".to_vec();
    action.data = pack(vec![
        ("pos".into(), vector(point)),
        ("dir".into(), vector([0.0, 1.0, 0.0])),
        ("skin_type".into(), visual.skin_type.into()),
    ]);
    Ok([
        hit_sfx,
        sound,
        crate::arena_messages::combat_action(&action)?,
    ])
}

/// A ground-height fallback has a contact point but no surface normal; retire
/// the tracker as a hit without manufacturing the normal-dependent effects.
pub(super) fn land(
    munitions: &mut RoomMunitions,
    owner: u64,
    id: crate::munitions::MunitionId,
    observer_frames: &mut Vec<(u64, Vec<u8>)>,
) {
    let is_tracker = munitions
        .owners
        .get(&owner)
        .and_then(|world| world.shells.get(&id))
        .is_some_and(|shell| is_tracker_weapon(shell.weapon_type));
    if is_tracker && let Some(shell) = super::take_shell(munitions, owner, id) {
        super::queue_emitter_delete(
            owner,
            &shell,
            crate::arena_messages::EmitterDestroyReason::Hit,
            observer_frames,
        );
    }
}
