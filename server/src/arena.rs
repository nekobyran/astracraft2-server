//! Original match rooms, scoped by match type, and their scene-owned tanks.

use crate::players::Player;
use crate::trial_messages::{self, BlueprintBlock, BlueprintData, StaticBlueprintData};
use crate::world::{self, World};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

#[path = "arena_combat.rs"]
pub mod combat;
#[path = "arena_attachment.rs"]
pub(crate) mod attachment;
#[path = "party_build.rs"]
pub mod party_build;
#[path = "arena_volley.rs"]
pub mod volley;

pub const FIRST_ARENA_MATCH_TYPE: u16 = 700;

/// Recovered `info_gameplay_3v3_const` repair channel and kit cadence.
pub const REPAIR_KIT_UPDATE_SECONDS: f64 = 45.0;
pub const REPAIR_PREPARE_SECONDS: f32 = 2.0;
pub const REPAIR_CAST_SECONDS: f32 = 4.0;
pub const REPAIR_KIT_TRIGGER_DISTANCE: f32 = 175.0;
/// Official s4 capture: 324 type=1001 arrives after death and 325 clears it
/// five seconds later.
pub const REVIVE_BUFF_SECONDS: f64 = 5.0;
pub const REPAIR_KIT_STATUS_COOLING: u8 = 0;
pub const REPAIR_KIT_STATUS_READY: u8 = 1;

pub const STARTER_GARAGE_MODE: u32 = 4;
pub const STARTER_BLUEPRINT_ID: u32 = 401;
pub(crate) const SCENE_PHYSICS_HZ: u32 = 30;
pub const BOT_TICK_SECONDS: f32 = 1.0 / SCENE_PHYSICS_HZ as f32;
pub type RoomId = u64;
pub type MemberId = [u8; 32];

/// Private party scenes use the selected native info_scene entrance and group.
fn party_scene(match_type: u16, scene_type: u16, collision_id: u32) -> Option<world::SceneConfig> {
    if match_type == 1201 && scene_type == 36 {
        return world::arena_scene_with_collision_id(match_type, collision_id);
    }
    static SCENES: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let catalog = SCENES.get_or_init(|| {
        serde_json::from_str(include_str!("../defaults/catalog.json"))
        .expect("embedded world catalog")
    });
    let scene = catalog
        .get("sceneDefault")?
        .get("scene")?
        .get(scene_type.to_string())?;
    let position = scene.get("entrance_pos")?;
    let direction = scene.get("entrance_rot")?.as_f64()?;
    let rotation = [0.0, (direction * 0.5).sin(), 0.0, (direction * 0.5).cos()];
    world::SceneConfig::from_json(&serde_json::json!({
        "scene_id": world::next_instance_scene_id((scene_type & 0xff) as u8),
        "match_type": match_type, "position": position, "direction": direction,
        "rotation": rotation, "weather": "sunny", "start_game_hour": 12,
        "season_id": 0, "run_side": 1, "collision_id": collision_id,
        "enable_master": 1, "enable_team": 0,
        "party_config": {
            "client_module": "combat_scene", "if_safe": 0,
            "open_settle_blueprint": 0, "open_repair_kit_spawn": 0,
            "open_switch_combat_blueprint": 0, "open_select_combat_blueprint": 1,
            "open_combat_rank_sync": 0, "open_energy": 0, "open_kill_goal": 0,
            "open_tank_repair": 1, "open_scene_robots": 0, "open_portal": 0,
            "open_scene_cc": 1, "open_scene_area_cc": 0, "open_team_cc": 0
        }
    }))
    .ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Participation {
    Choosing,
    Combat,
    Observing(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LobbyJoinError {
    Combat,
    Scene,
    RoomFull,
}

#[path = "lobby_motion.rs"]
mod lobby_motion;

pub struct ArenaMember {
    pub(crate) travel: lobby_motion::Travel,
    pub player: Player,
    /// This private match has committed its scene entry; not a client1203 gate.
    pub ready: bool,
    pub entered: bool,
    /// Game3027 tore this tank down. The member stays in the room, but its
    /// tank is no longer published until an explicit rebuild path.
    pub dismantled: bool,
    pub participation: Participation,
    /// Initial capture-room garage window. `Some` only while the first
    /// preparation round is waiting for this member's tank choice; death
    /// observer selections leave it unset because their plan is consumed by
    /// the next revive instead of an automatic combat transition.
    pub capture_selection_deadline: Option<f64>,
    /// True only for a choice tied to the room's shared preparation barrier.
    pub capture_selection_preparing: bool,
    pub plan: BlueprintData,
    /// Full body of the current life, including blocks destroyed since spawn.
    pub repair_plan: BlueprintData,
    pub respawn_plan: BlueprintData,
    pub snapshot: crate::client_gameplay::ClientSnapshot,
    /// Last Game1028 frame forwarded to peers. The next Game108 carries the
    /// source-frame stride as its native `sync_interval`, matching the client's
    /// jitter buffer contract instead of claiming every coalesced sample is a
    /// single 30 Hz step.
    pub last_relayed_physics_frame: Option<u32>,
    pub skills: BTreeMap<u64, combat::SkillState>,
    pub barrels: BTreeMap<u64, combat::BarrelSnapshot>,
    pub health: BTreeMap<u32, combat::BlockHealth>,
    /// Independent `shield` attribute of every ordinary 海王盾 block, keyed by
    /// the Game301/303 block hash. Seeded lazily from `health`; a revive or
    /// blueprint swap clears it so the next settlement starts full.
    pub shields: crate::combat_shield::OrdinaryShieldLedger,
    /// Native `revive_buff` window started by this tank's last revive. Hits
    /// that settle while it is open are discarded instead of damaging the
    /// tank that just re-entered.
    pub protected_until: Option<std::time::Instant>,
    /// Server-side twin of `module/space_beacon.nxs::Module.pos_deque`, sampled
    /// once per room tick from the authoritative pose.
    pub(crate) beacon: crate::identity_space_beacon::BeaconHistory,
    /// `component_skill_data_storage.has_repair_kit`: the kit guid absorbed by
    /// 3111050's first phase, consumed when the second phase heals a teammate.
    pub carried_repair_kit: Option<u64>,
}

pub struct ActiveForce {
    pub owner: MemberId,
    pub block_guid: u64,
    pub window: Option<combat::ForceWindow>,
    pub ended_at: Option<u32>,
}

/// One native Game1299 repair-kit entity owned by the room.
#[derive(Clone, Debug, PartialEq)]
pub struct RepairKit {
    pub guid: u64,
    pub position: [f32; 3],
    pub ready_at: f64,
}

impl RepairKit {
    pub fn ready(&self, now: f64) -> bool {
        now >= self.ready_at
    }

    pub fn cooled_time(&self, now: f64) -> f32 {
        (self.ready_at - now).max(0.0) as f32
    }

    pub fn status(&self, now: f64) -> u8 {
        if self.ready(now) {
            REPAIR_KIT_STATUS_READY
        } else {
            REPAIR_KIT_STATUS_COOLING
        }
    }
}

/// Authoritative native repair channel. A kit request consumes the kit when
/// the channel starts; 4672 (in-place) keeps `kit` empty.
#[derive(Clone, Debug, PartialEq)]
pub struct RepairJob {
    pub kit: Option<u64>,
    pub finish_at: f64,
}

/// Repair deadlines use the same Unix-seconds clock as repair jobs.
#[derive(Default)]
pub(crate) struct RoomRepairBlocks(BTreeMap<u64, f64>);

impl RoomRepairBlocks {
    pub(crate) fn is_blocked(&self, guid: u64, now: f64) -> bool {
        self.0.get(&guid).is_some_and(|until| now < *until)
    }
}

/// One native Game1306 shield door owned by the room. Model 182 and its
/// ColBuilder collision are client-side; only the pose is on the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepareBarrier {
    pub guid: u64,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
}

/// One revived tank's 1001 protection state, cleared with 325 after the
/// recovered five seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReviveBuff {
    pub guid: u64,
    pub del_at: f64,
}

pub struct ArenaRoom {
    pub world: World,
    pub(crate) creative_duels: BTreeSet<(u64, u64)>,
    pub(crate) physics_epoch: Instant,
    pub match_type: u16,
    /// Private 1201 guard until a real round phase is available.
    pub(crate) pk_1201_combat_started: bool,
    /// Private first-round bookkeeping and damage gate.
    pub(crate) pk_1201_round: Option<crate::identity::identity_pk_1201_round_core::PkRoundObservation>,
    pub capacity: usize,
    /// Finished rounds retain their members but cannot accept new matches.
    pub accepting_entrants: bool,
    /// Present when this instance was selected from the player-visible lobby
    /// room list. Several instances may carry the same lobby room id when an
    /// infinite-arena ruleset has ended and a fresh round is created.
    pub lobby_room_id: Option<u64>,
    pub members: BTreeMap<MemberId, ArenaMember>,
    /// This scene's own exported triangles, when the archive supplied them.
    /// `None` keeps the embedded infinite-arena fixture as the fallback.
    pub geometry: Option<std::sync::Arc<crate::arena_geometry::ArenaGeometry>>,
    /// Autonomous tanks owned by this scene; empty until a human scene ACK.
    pub bots: crate::arena_bot_runtime::RoomBotRuntime,
    pub combat_teams: BTreeMap<u64, u8>,
    pub combat_alive: BTreeMap<u64, bool>,
    /// Actual credited 1110 target death awaiting durable trial completion.
    pub(crate) stage_1110_kill: Option<(u64, u64)>,
    /// Confirmed deaths for the two waves in scene 112, including simultaneous kills.
    pub(crate) wave_credits: Vec<(u64, u64)>,
    /// Permission projection from the room's authoritative `info_buff` state.
    /// Durations and 324/325/394 remain owned by `CombatSkillRuntime`; this map
    /// is rebuilt from that runtime after every apply/tick/remove.
    pub(crate) spec_perms: BTreeMap<u64, BTreeSet<u8>>,
    /// `spec_perm.INVISIBLE` temporarily stops contributing to target/fire
    /// checks after a tank is damaged. The original client reveals the model
    /// for 0.75 s and re-enables stealth afterwards without removing the Buff.
    pub(crate) invisible_visible_until: BTreeMap<u64, Instant>,
    /// Native repair-kit entities and channels for the 600/604 capture rooms.
    pub repair_kits: Vec<RepairKit>,
    pub repairs: BTreeMap<u64, RepairJob>,
    pub(crate) repair_blocks: RoomRepairBlocks,
    /// 600/604 starting gates. Empty once the preparation window closes.
    pub prepare_barriers: Vec<PrepareBarrier>,
    pub volleys: volley::VolleyLedger,
    /// Server-authoritative munitions for this room. Damage, speed, range and
    /// blast radius come from the firing weapon's recovered row.
    pub munitions: volley::RoomMunitions,
    pub forces: BTreeMap<u32, ActiveForce>,
    pub(crate) tethers: crate::arena_tether::RoomTethers,
    pub(crate) charge_rays: combat::charge_ray_runtime::RoomChargeRays,
    pub(crate) piercing_rays: crate::identity::identity_piercing_ray_3104010::PiercingRayAims,
    pub(crate) gravity_guns: crate::arena_gravity_gun::RoomGravityGuns,
    pub(crate) emp_silence: crate::arena_emp_silence::RoomEmpSilence,
    pub(crate) fireguns: crate::arena::combat::firegun::RoomFireguns,
    pub(crate) stage_gatling: Option<crate::identity::identity_stage_gatling::Burst>,
    pub(crate) bomb_planes: combat::bomb_plane::RoomBombPlanes,
    pub(crate) quantum: combat::quantum::RoomQuantum,
    pub(crate) shock_projectiles: Vec<combat::shock::ShockProjectile>,
    pub(crate) minelayers: combat::mines::RoomMinelayers,
    pub(crate) emp_projectiles: Vec<combat::emp_trap::EmpProjectile>,
    pub(crate) guide_projectiles: Vec<crate::identity::identity_guide_3604010::GuideProjectile>,
    pub(crate) cluster_projectiles: Vec<crate::identity::identity_cluster_tracker::ClusterProjectile>,
    pub(crate) cluster_showroom_energy: crate::identity::identity_cluster_tracker::RoomShowroomEnergy,
    pub(crate) cluster_showroom_target: Option<crate::identity::identity_cluster_showroom_target::PracticeTarget>,
    pub(crate) copy_tanks: crate::identity::identity_copy_tank::RoomCopyTanks,
    pub(crate) airdefence: crate::identity::identity_airdefence::RoomAirDefence,
    pub(crate) flash_projectiles: Vec<crate::identity::identity_flash::FlashProjectile>,
    pub(crate) balloon_bombs: combat::balloon_bomb::RoomBalloonBombs,
    pub next_force_id: u32,
    /// `(attacker, bullet_guid, target, block_hash)` of the projectile hit
    /// reports already settled, so a replayed Game3020 body cannot damage one
    /// block twice while a piercing shot can still settle its other targets.
    pub recent_bullets: std::collections::BTreeSet<(u64, u64, u64, u32)>,
    /// Extra splash hits produced while the direct projectile hit settles.
    /// `hit_tick` drains them into the same broadcast/death flow.
    pending_blast: Vec<HitOutcome>,
    /// Present only for the 700-704 infinite-arena family.
    pub infinite: Option<crate::arena_infinite::InfiniteArena>,
    /// Party/creative blocks for the 300/301 multiplayer creative rows. `None`
    /// keeps every other room untouched and never enters the block request path.
    pub party_build: Option<party_build::BuildSession>,
    /// Set when this instance is the private editor room of one party id.
    pub party_editor: Option<u64>,
    /// Server-owned 3111020 detector entities. Each lives for the recovered
    /// `emit_3111020.lasting_time` and broadcasts 382/383.
    pub detectors: Vec<crate::identity_instruments::DetectorEntity>,
    pub(crate) detector_flights: crate::identity_detector_flight::RoomDetectorFlights,
    pub(crate) phantom_decoys: crate::identity::identity_phantom_decoy::RoomPhantomDecoys,
    pub(crate) aero_toggles: crate::identity_aero_toggle::RoomAeroToggles,
    /// Active 3411020 magnet links, cleared by 387 type=2 at expiry/cancel/death.
    pub(crate) magnets: crate::arena_magnet::RoomMagnets,
    /// Revived tanks whose 1001 protection buff still has to be removed.
    pub revive_buffs: Vec<ReviveBuff>,
}

/// Apply a blast's distance curve to the damage column one target spends.
fn attenuate_splash(
    route: crate::combat_damage::DamageRoute,
    blast: &combat::GrenadeBlast,
    distance: f32,
) -> crate::combat_damage::DamageRoute {
    use crate::combat_damage::DamageRoute;
    match route {
        DamageRoute::Hull {
            damage,
            versus_core,
        } => DamageRoute::Hull {
            damage: blast.damage_at(damage, distance),
            versus_core,
        },
        DamageRoute::OrdinaryShield { shield_damage } => DamageRoute::OrdinaryShield {
            shield_damage: blast.damage_at(shield_damage, distance),
        },
        other => other,
    }
}

// Two upright walking legs extend five cells below their anchors. The
// training entrance is aligned to the lowest cell, not the core. Only the
// paired, level support layout has been measured in the Android client.
fn walking_leg_lift(plan: &BlueprintData) -> Option<f32> {
    let mut legs = plan.plan.iter().filter(|block| block.block_type == 3503010);
    let left = legs.next()?;
    let right = legs.next()?;
    if legs.next().is_some() || left.rotation != 0 || right.rotation != 0 {
        return None;
    }
    let [x1, y1, z1] = left.position.as_slice() else { return None };
    let [x2, y2, z2] = right.position.as_slice() else { return None };
    if *y1 != -1 || y1 != y2 || z1 != z2 || x1.abs_diff(*x2) != 2 {
        return None;
    }
    if plan.plan.iter().any(|block| !matches!(block.block_type, 1001 | 2010 | 3503010)) {
        return None;
    }
    Some((5.0 - f32::from(*y1)) * 10.0)
}

/// A garage download can strip the scene IDs. Restore them only for blocks
/// still occupying the same grid position with the same orientation.
pub(crate) fn match_refit_blocks(current: &BlueprintData, next: &mut BlueprintData) {
    let original: BTreeMap<_, _> = current.plan.iter()
        .map(|b| ((b.block_type, b.rotation, b.position.as_slice()), b.id))
        .collect();
    let live: BTreeSet<_> = current.plan.iter().map(|b| (b.id, b.block_type)).collect();
    let mut reserved: BTreeSet<_> = next.plan.iter()
        .filter(|b| live.contains(&(b.id, b.block_type)))
        .map(|b| b.id)
        .collect();
    for block in &mut next.plan {
        // Explicit scene IDs follow their blocks when a player moves them.
        if live.contains(&(block.id, block.block_type)) {
            continue;
        }
        let key = (block.block_type, block.rotation, block.position.as_slice());
        if let Some(&id) = original.get(&key)
            && reserved.insert(id)
        {
            block.id = id;
        }
    }
}

impl ArenaRoom {
    /// Opens the native `revive_buff` window of one tank (human or robot).
    /// Match rows 700-704 name `revive_buff: 1010`; the server keeps the
    /// window length explicit because the original buff duration is built by
    /// script and is not in the decodable literal tables.
    pub fn start_revive_protection(&mut self, tank: u64, seconds: f32) {
        let seconds = seconds.clamp(0.0, 30.0);
        if seconds <= 0.0 {
            return;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs_f32(seconds);
        if let Some(member) = self
            .members
            .values_mut()
            .find(|member| member.player.id.get() as u64 == tank)
        {
            member.protected_until = Some(until);
        }
        self.bots.protect_robot(tank, seconds);
    }

    /// True while the tank's revive protection still discards damage.
    pub fn is_revive_protected(&self, tank: u64) -> bool {
        if self
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == tank)
            .and_then(|member| member.protected_until)
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            return true;
        }
        self.bots.is_protected(tank)
    }

    pub fn pending_blast_core_targets(&self) -> Vec<u64> {
        self.pending_blast
            .iter()
            .filter(|outcome| outcome.broken && combat::is_core(outcome.block_type))
            .map(|outcome| outcome.target)
            .collect()
    }

    pub(crate) fn pending_blast_hits(&self) -> impl Iterator<Item = &HitOutcome> {
        self.pending_blast.iter()
    }

    pub(crate) fn pk_1201_damage_allowed(&self) -> bool {
        if self.match_type != 1201 {
            return true;
        }
        self.members.values().filter(|member| member.entered && !member.dismantled
            && member.participation == Participation::Combat).count() == 2
            && self.pk_1201_round.as_ref().is_some_and(|round| round.damage_allowed())
    }

    pub fn scene_id(&self) -> u64 {
        self.world.scene_id()
    }
    /// Stable `info_scene` group used as the party map key. `scene_id` itself is
    /// a per-room instance id, so a new room would never find its saved map.
    pub fn map_scene_id(&self) -> u32 {
        (self.scene_id() & 0xFF) as u32
    }
    pub fn match_type(&self) -> u16 {
        self.match_type
    }
    /// The fixed directory room keeps mode 0 internally but enters as a party.
    pub fn client_match_type(&self) -> u16 {
        if self.lobby_room_id == Some(crate::lobby_rooms::LOBBY_ROOM_ID) && self.match_type == 0 {
            crate::lobby_rooms::SOCIAL_PARTY_MATCH_TYPE
        } else {
            self.match_type
        }
    }
    /// Tower anchor for this room's concrete scene group.
    ///
    /// The low byte of the instance id is the recovered `info_scene` group, so
    /// a room that picked 213/230/140 gets that venue's tower instead of the
    /// match type's preview scene.
    pub fn mode_anchor(&self) -> [f32; 3] {
        let scene = self.map_scene_id() as u16;
        crate::capture_maps::map(scene)
            .map(|map| map.tower_position(self.geometry.as_deref()))
            .unwrap_or_else(|| {
                crate::identity::modes::policy_mode_anchor(
                    self.match_type,
                    self.world.initial_snapshot().pos,
                )
            })
    }
    pub fn lobby_room_id(&self) -> Option<u64> {
        self.lobby_room_id
    }
    pub fn is_creative(&self) -> bool {
        party_build::is_creative_match(self.match_type)
    }

    /// Create the two room-owned repair kits on first scene entry. Positions
    /// come from the same per-scene `capture_maps` row consumed by the revive
    /// packets, preparation gates and navigation bake.
    pub fn ensure_repair_kits(&mut self, _now: f64) {
        if !matches!(self.match_type, 600 | 602 | 603 | 604) || !self.repair_kits.is_empty() {
            return;
        }
        let Some(map) = crate::capture_maps::map(self.map_scene_id() as u16) else {
            return;
        };
        for index in 0..map.repair_kits.len() {
            let Some(position) = map.repair_kit_position(index, self.geometry.as_deref()) else {
                continue;
            };
            self.repair_kits.push(RepairKit {
                guid: crate::world::next_entity_guid(),
                position,
                // 0 marks an initially ready kit; `sync_repair_kits` only
                // announces cooling -> ready transitions.
                ready_at: 0.0,
            });
        }
    }

    /// Create the 600/604 preparation gates once. `poses` are the room's
    /// ground-sampled private-server spawn-platform poses, so a late joiner and
    /// every respawn see the same team half as the gate.
    pub fn ensure_prepare_barriers(&mut self, poses: &[([f32; 3], [f32; 4])]) -> bool {
        if !matches!(self.match_type, 600 | 602 | 604)
            || !self.prepare_barriers.is_empty()
            || poses.is_empty()
        {
            return false;
        }
        for (position, rotation) in poses {
            self.prepare_barriers.push(PrepareBarrier {
                guid: crate::world::next_entity_guid(),
                position: *position,
                rotation: *rotation,
            });
        }
        true
    }

    /// Full Game1306 creation for one client: first entry, late join or rejoin.
    pub fn prepare_barrier_frames(&self) -> Vec<Vec<u8>> {
        self.prepare_barriers
            .iter()
            .map(|barrier| {
                crate::arena_messages::encode_create_shield_door(
                    barrier.guid,
                    barrier.position,
                    barrier.rotation,
                )
            })
            .collect()
    }

    /// Game21 `c_del_entity` for every starting gate; the native generic
    /// delete removes the model and its ColBuilder collision together.
    pub fn release_prepare_barriers(&mut self) -> Vec<Vec<u8>> {
        self.prepare_barriers
            .drain(..)
            .map(|barrier| crate::arena_messages::delete_entity(barrier.guid))
            .collect()
    }

    /// Full native kit creation plus minimap info for one entering client.
    pub fn repair_kit_entry_frames(&self, now: f64) -> Vec<Vec<u8>> {
        if self.repair_kits.is_empty() {
            return Vec::new();
        }
        let mut frames = Vec::with_capacity(self.repair_kits.len() + 1);
        for kit in &self.repair_kits {
            frames.push(crate::arena_messages::encode_create_repair_kit(
                kit.guid,
                kit.position,
                [0.0, 0.0, 0.0, 1.0],
                kit.status(now),
            ));
        }
        frames.push(crate::arena_messages::encode_repair_kit_info(
            &self
                .repair_kits
                .iter()
                .map(|kit| {
                    (
                        kit.guid,
                        kit.position,
                        kit.cooled_time(now),
                        kit.status(now),
                    )
                })
                .collect::<Vec<_>>(),
        ));
        frames
    }

    /// Emit Game1318 when a cooling kit becomes ready.
    pub fn sync_repair_kits(&mut self, now: f64) -> Vec<Vec<u8>> {
        self.repair_kits
            .iter_mut()
            .filter_map(|kit| {
                (kit.ready_at != 0.0 && now >= kit.ready_at).then(|| {
                    kit.ready_at = 0.0;
                    crate::arena_messages::encode_repair_kit_status(
                        kit.guid,
                        REPAIR_KIT_STATUS_READY,
                    )
                })
            })
            .collect()
    }

    pub fn repair_kit_pickups(&self, now: f64) -> Vec<crate::arena_bot_runtime::BotPickup> {
        self.repair_kits
            .iter()
            .filter(|kit| kit.ready(now))
            .map(|kit| crate::arena_bot_runtime::BotPickup {
                guid: kit.guid,
                position: kit.position,
                kind: crate::arena_bot_runtime::BotPickupKind::RepairKit,
                available: true,
            })
            .collect()
    }

    pub fn repair_kit(&self, guid: u64) -> Option<&RepairKit> {
        self.repair_kits.iter().find(|kit| kit.guid == guid)
    }

    pub fn consume_repair_kit(&mut self, guid: u64, now: f64) -> bool {
        let Some(kit) = self.repair_kits.iter_mut().find(|kit| kit.guid == guid) else {
            return false;
        };
        if !kit.ready(now) {
            return false;
        }
        kit.ready_at = now + REPAIR_KIT_UPDATE_SECONDS;
        true
    }

    pub fn start_repair(&mut self, guid: u64, kit: Option<u64>, now: f64) -> bool {
        if self.repair_blocked(guid, now) || self.repairs.contains_key(&guid) {
            return false;
        }
        // Private-server policy: the free 4672 in-place channel keeps the
        // recovered 2s prepare but casts twice as long, so a native map kit
        // (2s prepare + 4s cast) is the faster repair.
        let seconds = if kit.is_some() {
            f64::from(REPAIR_PREPARE_SECONDS + REPAIR_CAST_SECONDS)
        } else {
            f64::from(REPAIR_PREPARE_SECONDS + REPAIR_CAST_SECONDS * 2.0)
        };
        self.repairs.insert(
            guid,
            RepairJob {
                kit,
                finish_at: now + seconds,
            },
        );
        true
    }

    pub fn cancel_repair(&mut self, guid: u64) -> bool {
        self.repairs.remove(&guid).is_some()
    }

    /// Restrict one tank through `deadline` without shortening an existing hit.
    pub(crate) fn block_repair_until(&mut self, guid: u64, deadline: f64) {
        self.repair_blocks
            .0
            .entry(guid)
            .and_modify(|until| *until = until.max(deadline))
            .or_insert(deadline);
    }

    pub(crate) fn repair_blocked(&self, guid: u64, now: f64) -> bool {
        self.repair_blocks.is_blocked(guid, now)
    }

    pub(crate) fn clear_repair_block(&mut self, guid: u64) {
        self.repair_blocks.0.remove(&guid);
    }

    pub fn due_repairs(&mut self, now: f64) -> Vec<u64> {
        let due: Vec<u64> = self
            .repairs
            .iter()
            .filter(|(_, job)| job.finish_at <= now)
            .map(|(guid, _)| *guid)
            .collect();
        for guid in &due {
            self.repairs.remove(guid);
        }
        due
    }

    /// Create the empty session on first use. The identity layer replaces it
    /// with a persisted map before the first scene ACK when one exists.
    pub fn ensure_party_build(&mut self) -> &mut party_build::BuildSession {
        let scene_id = u64::from(self.map_scene_id());
        self.party_build
            .get_or_insert_with(|| party_build::BuildSession::empty(scene_id))
    }
    pub fn place_party_block(
        &mut self,
        coord: [f32; 3],
        rotation: [f32; 4],
        block_type: u8,
        owner: u64,
    ) -> Option<party_build::BuildBlock> {
        self.ensure_party_build()
            .place(coord, rotation, block_type, owner)
    }
    pub fn remove_party_block_guid(&mut self, guid: u64) -> Option<party_build::BuildBlock> {
        self.party_build
            .as_mut()
            .and_then(|session| session.remove_guid(guid))
    }
    pub fn remove_party_block_coord(&mut self, coord: [f32; 3]) -> Option<party_build::BuildBlock> {
        self.party_build
            .as_mut()
            .and_then(|session| session.remove_coord(coord))
    }
    pub fn settle_entry_spawn(&mut self) {
        let entrance = self.world.initial_snapshot().pos;
        let surface = self
            .geometry
            .as_ref()
            .and_then(|geometry| geometry.ground_under(entrance));
        self.world.settle_spawn_on(surface);
    }

    pub fn entry_frames(
        &mut self,
        member: MemberId,
        now: u64,
        starter_skill_blueprint: Option<u32>,
    ) -> Result<Vec<Vec<u8>>, crate::world::WorldError> {
        self.settle_entry_spawn();
        self.entry_frames_with_player_pose(member, now, starter_skill_blueprint, None)
    }

    /// Encode an entry after settling the shared spawn and choosing the player's pose.
    pub fn entry_frames_with_player_pose(
        &mut self,
        member: MemberId,
        now: u64,
        starter_skill_blueprint: Option<u32>,
        mut player_pose: Option<([f32; 3], [f32; 4])>,
    ) -> Result<Vec<Vec<u8>>, crate::world::WorldError> {
        let calibrated_scene = self.match_type() == 400 && self.map_scene_id() == 203;
        let waiting_member = self.members.get_mut(&member).expect("room member");
        if !waiting_member.entered && player_pose.is_none() {
            // The world may have corrected the shared entrance against scene
            // geometry after this member was reserved. Use that same pose
            // for the owner's first Game110 and the viewers' entry frames.
            waiting_member.snapshot = self.world.initial_snapshot();
            waiting_member.travel = Default::default();
            waiting_member.last_relayed_physics_frame = None;
            // This original light chassis settled and drove at Y80 in the
            // installed client. The same chassis repeatedly bounced at the
            // recorded Y77 entrance. Do not move other vehicles or entrances.
            if calibrated_scene
                && waiting_member.snapshot.pos == [-1582.0, 77.0, -479.0]
                && world::recovered_tank_blueprint(10).is_some_and(|original| {
                    original.plan.len() == waiting_member.plan.plan.len()
                        && original.plan.iter().all(|expected| {
                            waiting_member.plan.plan.iter().any(|actual| {
                                actual.block_type == expected.block_type
                                    && actual.rotation == expected.rotation
                                    && actual.position == expected.position
                            })
                        })
                })
            {
                waiting_member.snapshot.pos[1] += 3.0;
                player_pose = Some((waiting_member.snapshot.pos, waiting_member.snapshot.rotation));
            } else if calibrated_scene
                && waiting_member.snapshot.pos == [-1582.0, 77.0, -479.0]
                && let Some(lift) = walking_leg_lift(&waiting_member.plan)
            {
                waiting_member.snapshot.pos[1] += lift;
                player_pose = Some((waiting_member.snapshot.pos, waiting_member.snapshot.rotation));
            }
        }
        let mut frames = self.world.enter_with_player_pose(
            &waiting_member.player,
            now,
            0,
            starter_skill_blueprint,
            player_pose,
        )?;
        frames.push(trial_messages::encode_match_game_sync(
            self.client_match_type(),
        ));
        Ok(frames)
    }

    /// One projectile may be settled once: a replayed Game3020 body must not
    /// damage the same block twice. The set is cleared instead of growing.
    pub fn accept_bullet(
        &mut self,
        attacker: u64,
        bullet_guid: u64,
        target: u64,
        block_hash: u32,
    ) -> bool {
        if self.recent_bullets.len() >= 1024 {
            self.recent_bullets.clear();
        }
        self.recent_bullets
            .insert((attacker, bullet_guid, target, block_hash))
    }

    /// Turns one resolved hit into the frames every client needs and runs the
    /// arena death flow when the core broke.
    pub fn hit_tick(
        &mut self,
        outcome: HitOutcome,
        source: crate::arena_infinite::DamageSource,
        now: f64,
    ) -> Result<crate::arena_infinite::ArenaTick, crate::arena_infinite::ArenaError> {
        let extra = std::mem::take(&mut self.pending_blast);
        let mut outcomes = Vec::with_capacity(1 + extra.len());
        outcomes.push(outcome);
        outcomes.extend(extra);
        let mut frames = Vec::new();
        for outcome in outcomes {
            self.reveal_after_damage(outcome.target);
            frames.extend(outcome.frames());
            if outcome.core_broken {
                let ticket = self
                    .members
                    .iter()
                    .find(|(_, member)| member.player.id.get() as u64 == outcome.target)
                    .map(|(ticket, _)| *ticket);
                if let Some(ticket) = ticket {
                    self.forces.retain(|_, force| force.owner != ticket);
                    let member = self
                        .members
                        .get_mut(&ticket)
                        .expect("ticket came from here");
                    member.skills.clear();
                    member.barrels.clear();
                    member.beacon.clear();
                } else {
                    self.bots.mark_dead(outcome.target);
                }
                // Capture/creative rooms own their deaths in ModeMatch and do
                // not carry InfiniteArena rules. Only a room with an actual
                // infinite ruleset settles the death here; requiring it made
                // every bot-killed capture core abort the whole room tick.
                if let Some(rules) = self.infinite.as_mut() {
                    let death = rules.apply_death_source(outcome.target, source, now)?;
                    frames.extend(death.frames);
                }
            }
        }
        Ok(crate::arena_infinite::ArenaTick {
            frames,
            ..Default::default()
        })
    }

    /// One resolved HP hit and the original feedback bodies it produces.
    pub fn resolve_member_hit(
        &mut self,
        ticket: MemberId,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        attacker: u64,
        attacker_pos: [f32; 3],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        let target = self.members.get(&ticket)?.player.id.get() as u64;
        let center = self.target_block_center(target, block_hash);
        let outcome = self.settle_member_hit(
            ticket,
            block_hash,
            damage,
            action_type,
            attacker,
            attacker_pos,
            break_core,
            catalog,
        )?;
        if let (Some(blast), Some(center)) = (catalog.grenade_blast(action_type), center) {
            self.queue_grenade_splash(
                attacker,
                target,
                block_hash,
                damage,
                action_type,
                center,
                break_core,
                blast,
                catalog,
            );
        }
        Some(outcome)
    }

    /// Settle a Game3023/3049 report against one ordinary shield block through
    /// the same routed settlement the HP path uses.
    ///
    /// `settle_member_hit_routed` owns the `IMMUTE`/revive/creative-duel
    /// gates, so a direct shield report cannot bypass them. The explicit
    /// `OrdinaryShield` route keeps the hit off block HP and reuses the one
    /// pool implementation instead of a second absorb algorithm.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_member_shield_hit(
        &mut self,
        ticket: MemberId,
        block_hash: u32,
        shield_damage: u16,
        action_type: &[u8],
        attacker: u64,
        attacker_pos: [f32; 3],
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        self.settle_member_hit_routed(
            ticket,
            block_hash,
            shield_damage,
            action_type,
            attacker,
            attacker_pos,
            false,
            catalog,
            Some(crate::combat_damage::DamageRoute::OrdinaryShield { shield_damage }),
        )
    }

    /// Robot variant of [`Self::resolve_member_shield_hit`].
    pub(crate) fn resolve_bot_shield_hit(
        &mut self,
        attacker: u64,
        target: u64,
        block_hash: u32,
        shield_damage: u16,
        action_type: &[u8],
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        self.settle_bot_hit_routed(
            attacker,
            target,
            block_hash,
            shield_damage,
            action_type,
            false,
            catalog,
            Some(crate::combat_damage::DamageRoute::OrdinaryShield { shield_damage }),
        )
    }

    fn settle_member_hit(
        &mut self,
        ticket: MemberId,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        attacker: u64,
        attacker_pos: [f32; 3],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        self.settle_member_hit_routed(
            ticket,
            block_hash,
            damage,
            action_type,
            attacker,
            attacker_pos,
            break_core,
            catalog,
            None,
        )
    }

    /// Settle one member hit with an already-resolved damage route.
    ///
    /// Splash attenuation needs the per-target column before applying the
    /// distance curve, so the caller passes the routed value and this entry
    /// must not re-apply `damage_vs_core`/`damage_vs_shield`.
    #[allow(clippy::too_many_arguments)]
    fn settle_member_hit_routed(
        &mut self,
        ticket: MemberId,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        attacker: u64,
        attacker_pos: [f32; 3],
        break_core: bool,
        catalog: &combat::CombatCatalog,
        route: Option<crate::combat_damage::DamageRoute>,
    ) -> Option<HitOutcome> {
        if !self.pk_1201_damage_allowed() {
            return None;
        }
        let (guid, hit, block_type, broken_guid, removed_guids, detached_hashes, skill_plan_frame) = {
            let target = self.members.get(&ticket)?.player.id.get() as u64;
            if self.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_IMMUTE) {
                return None;
            }
            if self.is_creative() && attacker != 0 && attacker != target {
                let pair = (attacker.min(target), attacker.max(target));
                if !self.creative_duels.contains(&pair) && self.bots.actor(attacker).is_none() {
                    return None;
                }
            }
            let member = self.members.get_mut(&ticket)?;
            if !member.entered || member.participation != Participation::Combat {
                return None;
            }
            // Native `revive_buff`: a tank that just respawned ignores hits
            // until its window closes.
            if member
                .protected_until
                .is_some_and(|until| std::time::Instant::now() < until)
            {
                return None;
            }
            let block_type = member.health.get(&block_hash)?.block_type;
            let guid = member.player.id.get() as u64;
            let damage = match route.unwrap_or_else(|| {
                crate::combat_damage::route_damage_for_action(
                    block_type,
                    action_type,
                    damage,
                    catalog,
                )
            }) {
                crate::combat_damage::DamageRoute::Hull { damage, .. } => damage,
                crate::combat_damage::DamageRoute::OrdinaryShield { shield_damage } => {
                    let mass = crate::arena_messages::plan_mass(catalog, &member.plan);
                    let hp = member.health.get(&block_hash)?.hp;
                    let blocks: Vec<(u32, u32)> = member
                        .health
                        .iter()
                        .map(|(hash, block)| (*hash, block.block_type))
                        .collect();
                    member.shields.sync_blocks(blocks);
                    let Some(settled) =
                        member.shields.absorb(block_hash, f32::from(shield_damage))
                    else {
                        // A closed or empty ordinary shield is still a
                        // collision surface. The recovered rows do not
                        // establish falling through to block HP.
                        return None;
                    };
                    // `settled.overflow` is intentionally dropped:
                    // `bullet.nxs::_perform_hit_tank_action` runs the shield
                    // action list instead of the emitter's damage action, and
                    // 124/126 shield-damage rows have no HP child. Only the
                    // charged 穿云 tier-3 rows name their own damage/overlap
                    // actions, which are separate weapon effects.
                    return Some(HitOutcome::shield(
                        guid,
                        block_hash,
                        hp,
                        block_type,
                        mass,
                        settled.sync,
                    ));
                }
                crate::combat_damage::DamageRoute::UltimateShield => {
                    // A landed hit spends no ultimate energy: the
                    // `info_ult_skill` row has no per-hit field, the client
                    // only drains `energy_consume_per_sec` while open, and
                    // `ult_shield_actions` carries no shield-damage attribute.
                    // Publish the ledger's current 303 state unchanged.
                    let mass = crate::arena_messages::plan_mass(catalog, &member.plan);
                    let hp = member.health.get(&block_hash)?.hp;
                    let block_guid = member.health.get(&block_hash)?.block_guid;
                    let Some(sync) = member
                        .skills
                        .get(&block_guid)
                        .map(crate::arena::combat::SkillState::shield_sync)
                    else {
                        return None;
                    };
                    return Some(HitOutcome::shield(
                        guid, block_hash, hp, block_type, mass, sync,
                    ));
                }
                crate::combat_damage::DamageRoute::UnresolvedShieldDamage => return None,
            };
            let hit = combat::apply_hit(&mut member.health, block_hash, damage)?;
            let block = member.health.get(&hit.block_hash)?;
            let block_type = block.block_type;
            let block_guid = block.block_guid;
            let mut broken_guid = None;
            let mut removed_guids = Vec::new();
            let mut detached_hashes = None;
            let mut skill_plan_frame = None;
            if hit.is_destroyed() && (!combat::is_core(block_type) || break_core) {
                let before_skill_plan = member.plan.skill_plan.clone();
                let removed = if combat::is_core(block_type) {
                    vec![(hit.block_hash, block_guid)]
                } else {
                    match attachment::detached(&member.plan, &member.health, block_guid) {
                        Ok(removed) => {
                            // Existing combat captures list the newly detached
                            // blocks before the directly hit attachment.
                            let mut hashes = removed.iter().skip(1).map(|item| item.0).collect::<Vec<_>>();
                            hashes.push(hit.block_hash);
                            detached_hashes = Some(hashes);
                            removed
                        }
                        Err(error) => {
                            eprintln!("attachment graph unavailable after block hit: {error}");
                            vec![(hit.block_hash, block_guid)]
                        }
                    }
                };
                for (hash, removed_guid) in removed {
                    member.health.remove(&hash);
                    member.skills.remove(&removed_guid);
                    member.barrels.remove(&removed_guid);
                    self.aero_toggles.remove_block(guid, removed_guid);
                    self.piercing_rays.clear_block(ticket, removed_guid);
                    removed_guids.push(removed_guid);
                }
                member.plan.plan.retain(|entry| !removed_guids.contains(&entry.id));
                let shield_blocks: Vec<_> = member.health.iter()
                    .map(|(&hash, block)| (hash, block.block_type)).collect();
                member.shields.sync_blocks(shield_blocks);
                // Game360 only when the destroyed block actually owned a HUD
                // button. The native bindings are keyed by block position, so
                // the surviving positions are resolved against the remaining
                // live blocks; `1000 update_tank` stays untouched.
                let surviving: Vec<[f32; 3]> = member
                    .plan
                    .plan
                    .iter()
                    .filter_map(|block| {
                        let position = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
                        Some([
                            f32::from(position[0]),
                            f32::from(position[1]),
                            f32::from(position[2]),
                        ])
                    })
                    .collect();
                let mut filtered = before_skill_plan.clone();
                for button in &mut filtered {
                    button
                        .block_positions
                        .retain(|position| surviving.contains(position));
                }
                filtered.retain(|button| !button.block_positions.is_empty());
                if filtered != before_skill_plan {
                    let only_core_left = member.plan.plan.len() == 1
                        && member
                            .plan
                            .plan
                            .first()
                            .is_some_and(|block| combat::is_core(block.block_type));
                    skill_plan_frame = Some(crate::arena_messages::update_skill_plan(
                        member.player.id.get() as u64,
                        &filtered,
                        1,
                        u8::from(only_core_left),
                    ));
                    member.plan.skill_plan = filtered;
                }
                broken_guid = Some(block_guid);
            }
            (member.player.id.get() as u64, hit, block_type, broken_guid, removed_guids, detached_hashes, skill_plan_frame)
        };
        if !removed_guids.is_empty() {
            self.forces.retain(|_, force| !removed_guids.contains(&force.block_guid));
        }
        let member = self.members.get(&ticket)?;
        let mass = crate::arena_messages::plan_mass(catalog, &member.plan);
        let drop_geometry = detached_hashes.as_deref().map(|hashes| {
            let mode = crate::blueprints::garage_mode(member.plan.id);
            (hashes, crate::arena_messages::plan_geometry(catalog, mode, &member.plan, mass))
        });
        let drop_fx = broken_guid
            .and_then(|block_guid| {
                combat::CombatCatalog::damage_weapon_type(action_type)
                    .map(|weapon_type| (block_guid, weapon_type))
            })
            .map(|(block_guid, weapon_type)| {
                catalog.drop_effect_records(attacker, guid, block_guid, weapon_type)
            })
            .unwrap_or_default();
        let mut outcome = HitOutcome::new(
            guid,
            attacker,
            hit,
            block_type,
            mass,
            action_type,
            broken_guid.is_some(),
            break_core,
            Some((attacker, attacker_pos)),
            drop_fx,
            drop_geometry,
        );
        // Game360 follows the same 301/1022/1021 break batch; `update_tank`
        // (1000) is untouched and both frames coexist. `room_hit_tick` owns the
        // delivery so tank-hit frame-order contracts stay unchanged.
        if let Some(body) = skill_plan_frame {
            outcome.skill_plan = Some(body);
        }
        Some(outcome)
    }

    /// The same settlement for one autonomous robot's tank.
    pub fn resolve_bot_hit(
        &mut self,
        target: u64,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        self.resolve_bot_hit_from(
            target,
            target,
            block_hash,
            damage,
            action_type,
            break_core,
            catalog,
        )
    }

    /// Keep the existing reported-hit routing while retaining the reporting
    /// shooter's identity for the separately accounted HP outcomes.
    pub(crate) fn resolve_bot_reported_hit(
        &mut self,
        attacker: u64,
        target: u64,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        let first_extra = self.pending_blast.len();
        let mut outcome = self.resolve_bot_hit(
            target, block_hash, damage, action_type, break_core, catalog,
        )?;
        outcome.damage_attacker = attacker;
        for extra in &mut self.pending_blast[first_extra..] {
            extra.damage_attacker = attacker;
        }
        Some(outcome)
    }

    pub fn resolve_bot_hit_from(
        &mut self,
        attacker: u64,
        target: u64,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        let center = self.target_block_center(target, block_hash);
        let outcome = self.settle_bot_hit(
            attacker,
            target,
            block_hash,
            damage,
            action_type,
            break_core,
            catalog,
        )?;
        if let (Some(blast), Some(center)) = (catalog.grenade_blast(action_type), center) {
            self.queue_grenade_splash(
                attacker,
                target,
                block_hash,
                damage,
                action_type,
                center,
                break_core,
                blast,
                catalog,
            );
        }
        Some(outcome)
    }

    /// Resolve one engine shell against one block through the existing hit
    /// entries. Pre-attenuated area hits use `settle_*` so they cannot queue a
    /// second splash; direct hits keep the existing `resolve_*` feedback path.
    pub fn resolve_shell_hit(
        &mut self,
        shell: &volley::BotShellHit,
        target: (u64, u32),
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        let (target, block_hash) = target;
        let damage = self.shell_damage_for_block(shell, target, block_hash, catalog);
        let numbered = format!("damage_{}_0", shell.weapon_type);
        let emitted = format!("emit_{}", shell.weapon_type);
        let mut action = catalog
            .emitter_hit_action_id(&emitted, shell.weapon_type)
            .filter(|name| catalog.actions.contains_key(name))
            .or_else(|| {
                catalog
                    .actions
                    .get_key_value(&numbered)
                    .map(|(key, _)| key.clone())
            })
            .or_else(|| {
                catalog
                    .damage_action_id(shell.weapon_type)
                    .map(str::to_owned)
            })
            .unwrap_or(numbered);
        // A projectile body can inherit another variant's overlap action
        // (`emit_5104011` -> `overlap_5104010_3`), so the hit name alone does
        // not name a shield attribute. When the target is an ordinary shield
        // and the hit name carries no shield column, route the exact
        // `attr_subshield_*` child of the firing emitter row.
        if self
            .block_type_of(target, block_hash)
            .is_some_and(combat::is_shield_block)
            && catalog.shield_damage_for_action(action.as_bytes()).is_none()
            && let Some(shield_action) = catalog.shield_action_for_emitter(&emitted)
        {
            action = shield_action;
        }
        let ticket = self
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == target)
            .map(|(ticket, _)| *ticket);
        if shell.area {
            match ticket {
                Some(ticket) => self.settle_member_hit(
                    ticket,
                    block_hash,
                    damage,
                    action.as_bytes(),
                    shell.intent.tank_guid,
                    shell.position,
                    break_core,
                    catalog,
                ),
                None => self.settle_bot_hit(
                    shell.intent.tank_guid,
                    target,
                    block_hash,
                    damage,
                    action.as_bytes(),
                    break_core,
                    catalog,
                ),
            }
        } else {
            match ticket {
                Some(ticket) => self.resolve_member_hit(
                    ticket,
                    block_hash,
                    damage,
                    action.as_bytes(),
                    shell.intent.tank_guid,
                    shell.position,
                    break_core,
                    catalog,
                ),
                None => self.resolve_bot_hit_from(
                    shell.intent.tank_guid,
                    target,
                    block_hash,
                    damage,
                    action.as_bytes(),
                    break_core,
                    catalog,
                ),
            }
        }
    }

    /// The recovered weapon table splits damage into module/core/shield/
    /// building columns. Tank blocks only currently resolve module and core:
    /// a core block takes `damage_vs_core` even when the weapon's module and
    /// core columns differ (recovered case: 3204020, 300 vs 450).
    fn shell_damage_for_block(
        &self,
        shell: &volley::BotShellHit,
        target: u64,
        block_hash: u32,
        catalog: &combat::CombatCatalog,
    ) -> u16 {
        match self.block_type_of(target, block_hash) {
            Some(block_type) if combat::is_core(block_type) => catalog
                .weapon_damage(shell.weapon_type)
                .map_or(shell.damage, |damage| damage.damage_vs_core),
            _ => shell.damage,
        }
    }

    fn block_type_of(&self, target: u64, block_hash: u32) -> Option<u32> {
        self
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == target)
            .and_then(|member| member.health.get(&block_hash))
            .map(|block| block.block_type)
            .or_else(|| {
                self.bots
                    .health(target)
                    .and_then(|health| health.get(&block_hash))
                    .map(|block| block.block_type)
            })
    }

    fn settle_bot_hit(
        &mut self,
        attacker: u64,
        target: u64,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        break_core: bool,
        catalog: &combat::CombatCatalog,
    ) -> Option<HitOutcome> {
        self.settle_bot_hit_routed(
            attacker,
            target,
            block_hash,
            damage,
            action_type,
            break_core,
            catalog,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn settle_bot_hit_routed(
        &mut self,
        attacker: u64,
        target: u64,
        block_hash: u32,
        damage: u16,
        action_type: &[u8],
        break_core: bool,
        catalog: &combat::CombatCatalog,
        route: Option<crate::combat_damage::DamageRoute>,
    ) -> Option<HitOutcome> {
        if !self.pk_1201_damage_allowed() {
            return None;
        }
        if self.bots.is_protected(target)
            || self.has_spec_perm(target, crate::combat_status::COMBAT_SPEC_IMMUTE)
        {
            return None;
        }
        if self.is_creative() && attacker != 0 && attacker != target {
            let pair = (attacker.min(target), attacker.max(target));
            if !self.creative_duels.contains(&pair) && self.bots.actor(attacker).is_none() {
                return None;
            }
        }
        let block = self.bots.health(target)?.get(&block_hash)?.clone();
        let block_type = block.block_type;
        let hp = block.hp;
        let damage = match route.unwrap_or_else(|| {
            crate::combat_damage::route_damage_for_action(
                block_type,
                action_type,
                damage,
                catalog,
            )
        }) {
            crate::combat_damage::DamageRoute::Hull { damage, .. } => damage,
            crate::combat_damage::DamageRoute::OrdinaryShield { shield_damage } => {
                let sync = self
                    .bots
                    .absorb_shield(target, block_hash, f32::from(shield_damage))?
                    .sync;
                let mass = {
                    let plan = self.bots.actor(target)?.blueprint();
                    crate::arena_messages::plan_mass(catalog, plan)
                };
                return Some(HitOutcome::shield(
                    target, block_hash, hp, block_type, mass, sync,
                ));
            }
            // The robot runtime has no ultimate-energy ledger. Do not invent
            // one and do not fall through to block HP.
            crate::combat_damage::DamageRoute::UltimateShield
            | crate::combat_damage::DamageRoute::UnresolvedShieldDamage => return None,
        };
        let (hit, block_type, broken_guid) = {
            // The runtime owns the robot's revive window; a protected robot
            // discards the hit before any HP is written.
            let hit = self.bots.apply_block_hit(target, block_hash, damage)?;
            let block = self.bots.health(target)?.get(&hit.block_hash)?.clone();
            let block_type = block.block_type;
            let block_guid = block.block_guid;
            let mut broken_guid = None;
            if hit.is_destroyed() && (!combat::is_core(block_type) || break_core) {
                self.bots.health_mut(target)?.remove(&hit.block_hash);
                broken_guid = Some(block_guid);
            }
            (hit, block_type, broken_guid)
        };
        if let Some(block_guid) = broken_guid {
            self.bots.remove_block(target, block_guid, catalog);
        }
        let plan = self.bots.actor(target)?.blueprint();
        let mass = crate::arena_messages::plan_mass(catalog, plan);
        let drop_fx = broken_guid
            .and_then(|block_guid| {
                combat::CombatCatalog::damage_weapon_type(action_type).map(|weapon_type| {
                    catalog.drop_effect_records(attacker, target, block_guid, weapon_type)
                })
            })
            .unwrap_or_default();
        Some(HitOutcome::new(
            target,
            attacker,
            hit,
            block_type,
            mass,
            action_type,
            broken_guid.is_some(),
            break_core,
            None,
            drop_fx,
            None,
        ))
    }

    pub(crate) fn target_block_center(&self, target: u64, block_hash: u32) -> Option<[f32; 3]> {
        if let Some(member) = self
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == target)
        {
            return Some(volley::block_world_position(member.snapshot, block_hash));
        }
        self.bots
            .actor(target)
            .map(|actor| volley::block_world_position(actor.snapshot(), block_hash))
    }

    pub(crate) fn has_spec_perm(&self, target: u64, permission: u8) -> bool {
        self.has_spec_perm_at(target, permission, Instant::now())
    }

    pub(crate) fn has_spec_perm_at(
        &self,
        target: u64,
        permission: u8,
        now: Instant,
    ) -> bool {
        if permission == crate::combat_status::COMBAT_SPEC_INVISIBLE
            && self
                .invisible_visible_until
                .get(&target)
                .is_some_and(|until| now < *until)
        {
            return false;
        }
        self.spec_perms
            .get(&target)
            .is_some_and(|permissions| permissions.contains(&permission))
    }

    /// Original `spec_perm._evt_tank_invisible_damaged`: a damaging hit shows
    /// the tank for 0.75 s, then the still-active Buff becomes invisible again.
    pub(crate) fn reveal_after_damage(&mut self, target: u64) {
        self.reveal_after_damage_at(target, Instant::now());
    }

    pub(crate) fn reveal_after_damage_at(&mut self, target: u64, now: Instant) {
        let invisible = self
            .spec_perms
            .get(&target)
            .is_some_and(|permissions| {
                permissions.contains(&crate::combat_status::COMBAT_SPEC_INVISIBLE)
            });
        if invisible {
            self.invisible_visible_until
                .insert(target, now + Duration::from_millis(750));
        }
    }

    /// One tank's life changed (revive, rebuild or departure). Pending
    /// witnesses and the old life's in-flight robot bodies both name blocks of
    /// that life, so neither may settle against the new one.
    pub fn invalidate_life(&mut self, guid: u64) {
        self.aero_toggles.remove_owner(guid);
        self.clear_repair_block(guid);
        self.invisible_visible_until.remove(&guid);
        self.volleys.invalidate_life(guid);
        if let Some((ticket, member)) = self
            .members
            .iter_mut()
            .find(|(_, member)| member.player.id.get() as u64 == guid)
        {
            self.fireguns.clear_owner(*ticket);
            self.bomb_planes.clear(*ticket);
            self.piercing_rays.clear_member(*ticket);
            member.travel = Default::default();
            member.last_relayed_physics_frame = None;
            member.beacon.clear();
        }
        self.bots
            .projectiles
            .retain(|body| body.intent.tank_guid != guid && body.intent.target_guid != guid);
    }

    /// Settle every other enemy block inside the recovered emit envelope. The
    /// direct block is excluded, so one projectile cannot damage it twice.
    #[allow(clippy::too_many_arguments)]
    fn queue_grenade_splash(
        &mut self,
        owner: u64,
        direct_target: u64,
        direct_block: u32,
        base_damage: u16,
        action_type: &[u8],
        center: [f32; 3],
        break_core: bool,
        blast: combat::GrenadeBlast,
        catalog: &combat::CombatCatalog,
    ) {
        for hit in volley::grenade_targets(
            self,
            owner,
            center,
            blast.radius,
            Some((direct_target, direct_block)),
        ) {
            let Some(route) = self.block_type_of(hit.target, hit.block_hash).map(|block_type| {
                crate::combat_damage::route_damage_for_action(
                    block_type,
                    action_type,
                    base_damage,
                    catalog,
                )
            }) else {
                continue;
            };
            // The distance curve applies to the column this target spends:
            // a core takes `damage_vs_core` scaled by the blast, an ordinary
            // shield takes its `attr_subshield_*` scaled the same way.
            let route = attenuate_splash(route, &blast, hit.distance);
            if matches!(
                route,
                crate::combat_damage::DamageRoute::Hull { damage: 0, .. }
                    | crate::combat_damage::DamageRoute::OrdinaryShield { shield_damage: 0 }
                    | crate::combat_damage::DamageRoute::UnresolvedShieldDamage
            ) {
                continue;
            }
            let ticket = self
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == hit.target)
                .map(|(ticket, _)| *ticket);
            let outcome = match ticket {
                Some(ticket) => self.settle_member_hit_routed(
                    ticket,
                    hit.block_hash,
                    0,
                    action_type,
                    owner,
                    center,
                    break_core,
                    catalog,
                    Some(route),
                ),
                None => self.settle_bot_hit_routed(
                    owner,
                    hit.target,
                    hit.block_hash,
                    0,
                    action_type,
                    break_core,
                    catalog,
                    Some(route),
                ),
            };
            if let Some(outcome) = outcome {
                self.pending_blast.push(outcome);
            }
        }
    }
}

/// One resolved block hit plus the bodies every client needs. `broadcast`
/// reaches every entered member, so the shooter sees its own hit land and the
/// victim sees its HP drop; `victim` is the Game1030 "自己被攻击" body for the
/// victim alone.
pub struct HitOutcome {
    pub target: u64,
    /// Identity supplied to the accepted hull settlement, not a wire field.
    pub(crate) damage_attacker: u64,
    pub block_hash: u32,
    pub before_hp: u16,
    pub after_hp: u16,
    pub block_type: u32,
    /// Whole-tank mass after the destroyed block left the blueprint.
    pub mass: f32,
    /// The native damage action id; Game1022's `action_type` selects the
    /// recovered `drop_impulse` row for the debris.
    pub action_type: Vec<u8>,
    /// The hit block left the tank on this hit.
    pub broken: bool,
    /// The core reached zero and the caller still owns the death flow.
    pub core_broken: bool,
    pub broadcast: Vec<Vec<u8>>,
    pub victim: Vec<Vec<u8>>,
    /// Game1038 bodies carrying the recovered `destroy_actions` (`overlap_*`)
    /// presentation rows of the firing emitter. Observers replay the same
    /// debris frame the original client plays.
    pub drop_fx: Vec<Vec<u8>>,
    /// Present when this hit settled a shield state instead of block HP.
    pub shield: Option<crate::combat_shield::ShieldSync>,
    /// Game360 body emitted when the destroyed block owned a HUD button. Kept
    /// apart from `broadcast`/`frames()` so tank-hit contracts that pin the
    /// 301/1022/1021/1030 order stay untouched; `room_hit_tick` delivers it.
    pub skill_plan: Option<Vec<u8>>,
}

impl HitOutcome {
    #[allow(clippy::too_many_arguments)]
    fn new(
        target: u64,
        damage_attacker: u64,
        hit: combat::BlockHit,
        block_type: u32,
        mass: f32,
        action_type: &[u8],
        broken: bool,
        break_core: bool,
        feedback: Option<(u64, [f32; 3])>,
        drop_fx: Vec<Vec<u8>>,
        drop_geometry: Option<(&[u32], crate::arena_messages::PlanGeometry)>,
    ) -> Self {
        let destroyed = hit.is_destroyed();
        let core_broken = destroyed && combat::is_core(block_type) && !break_core;
        let mut broadcast = vec![crate::arena_messages::combat_hp(
            target,
            hit.block_hash,
            hit.after_hp,
        )];
        if broken {
            // Game1022 emits the drop event while the tank owns the instances;
            // isolated_block removes each listed block. Game1021 follows for
            // the hit block, with the same post-break physics.
            if let Some((hashes, geometry)) = drop_geometry {
                match crate::arena_messages::block_drop_with_geometry(target, hashes, action_type, 0, mass, geometry) {
                    Ok(drop) => broadcast.push(drop),
                    Err(error) => eprintln!("Game1022 encoding failed: {error:?}"),
                }
                broadcast.push(crate::arena_messages::block_destroy_with_geometry(target, hit.block_hash, mass, geometry));
            } else {
                match crate::arena_messages::block_drop(target, hit.block_hash, action_type, 0, mass) {
                    Ok(drop) => broadcast.push(drop),
                    Err(error) => eprintln!("Game1022 encoding failed: {error:?}"),
                }
                broadcast.push(crate::arena_messages::block_destroy(target, hit.block_hash, mass));
            }
        }
        let victim = feedback
            .map(|(attacker, position)| {
                crate::arena_messages::hero_damage(
                    attacker,
                    crate::arena_infinite::DMG_SRC_SHOT,
                    position,
                )
            })
            .into_iter()
            .collect();
        Self {
            target,
            damage_attacker,
            block_hash: hit.block_hash,
            before_hp: hit.before_hp,
            after_hp: hit.after_hp,
            block_type,
            mass,
            action_type: action_type.to_vec(),
            broken,
            core_broken,
            broadcast,
            victim,
            drop_fx,
            shield: None,
            skill_plan: None,
        }
    }

    fn shield(
        target: u64,
        block_hash: u32,
        hp: u16,
        block_type: u32,
        mass: f32,
        sync: crate::combat_shield::ShieldSync,
    ) -> Self {
        Self {
            target,
            damage_attacker: 0,
            block_hash,
            before_hp: hp,
            after_hp: hp,
            block_type,
            mass,
            action_type: Vec::new(),
            broken: false,
            core_broken: false,
            broadcast: vec![crate::arena_messages::combat_sync_shield(
                target,
                block_hash,
                sync.enabled,
                sync.status.unwrap_or(0.0),
            )],
            victim: Vec::new(),
            drop_fx: Vec::new(),
            shield: Some(sync),
            skill_plan: None,
        }
    }

    /// Frames in delivery order: the shared hit bodies, then the victim-only
    /// feedback. Each body is emitted exactly once per hit.
    pub fn frames(&self) -> Vec<crate::arena_infinite::ArenaFrame> {
        let mut frames = self
            .broadcast
            .iter()
            .map(|body| crate::arena_infinite::ArenaFrame {
                to: None,
                body: body.clone(),
            })
            .collect::<Vec<_>>();
        frames.extend(
            self.victim
                .iter()
                .map(|body| crate::arena_infinite::ArenaFrame {
                    to: Some(self.target),
                    body: body.clone(),
                }),
        );
        frames.extend(
            self.drop_fx
                .iter()
                .map(|body| crate::arena_infinite::ArenaFrame {
                    to: None,
                    body: body.clone(),
                }),
        );
        frames
    }
}

#[derive(Default)]
pub struct RoomRegistry {
    rooms: BTreeMap<RoomId, ArenaRoom>,
    /// Shared lazy loader for per-scene triangles; `None` disables scene
    /// geometry and keeps the embedded arena fixture only.
    scene_geometry: Option<crate::scene_triangles::SceneGeometryCache>,
}

impl RoomRegistry {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_scene_geometry(&mut self, cache: crate::scene_triangles::SceneGeometryCache) {
        self.scene_geometry = Some(cache);
    }
    pub fn scene_geometry(&self) -> Option<&crate::scene_triangles::SceneGeometryCache> {
        self.scene_geometry.as_ref()
    }

    /// The public social lobby has one persistent, unlimited in-process scene.
    pub fn ensure_social_lobby(
        &mut self,
        lobby: &crate::lobby_rooms::LobbyRoom,
    ) -> Result<RoomId, LobbyJoinError> {
        if lobby.id != crate::lobby_rooms::LOBBY_ROOM_ID || lobby.match_type != 0 {
            return Err(LobbyJoinError::Scene);
        }
        if let Some((&id, room)) = self.rooms.iter_mut().find(|(_, room)| {
            room.lobby_room_id == Some(crate::lobby_rooms::LOBBY_ROOM_ID) && room.match_type == 0
        }) {
            room.capacity = usize::MAX;
            return Ok(id);
        }
        let scene = world::lobby_party_scene().ok_or(LobbyJoinError::Scene)?;
        Ok(self.insert_room(scene, 0, usize::MAX, Some(lobby.id), None))
    }

    fn insert_room(
        &mut self,
        scene: world::SceneConfig,
        match_type: u16,
        capacity: usize,
        lobby_room_id: Option<u64>,
        party_editor: Option<u64>,
    ) -> RoomId {
        self.insert_room_world(World::new(scene), match_type, capacity, lobby_room_id, party_editor)
    }

    fn insert_room_world(
        &mut self,
        world: World,
        match_type: u16,
        capacity: usize,
        lobby_room_id: Option<u64>,
        party_editor: Option<u64>,
    ) -> RoomId {
        let infinite = crate::arena_infinite::InfiniteArena::new(
            match_type,
            crate::arena_infinite::ArenaPolicy::new(vec![world.initial_snapshot().pos]),
        )
        .ok();
        let id = world.scene_id();
        let scene_group = (id & 0xFF) as u16;
        let geometry = match self.scene_geometry.as_mut() {
            Some(cache) => match cache.acquire(scene_group) {
                Ok(geometry) => geometry,
                Err(error) => {
                    eprintln!("scene geometry unavailable scene={scene_group}: {error}");
                    None
                }
            },
            None => None,
        };
        self.rooms.insert(
            id,
            ArenaRoom {
                world,
                creative_duels: BTreeSet::new(),
                physics_epoch: Instant::now(),
                match_type,
                pk_1201_combat_started: false,
                pk_1201_round: (match_type == 1201).then(Default::default),
                capacity,
                accepting_entrants: true,
                lobby_room_id,
                members: BTreeMap::new(),
                geometry,
                bots: crate::arena_bot_runtime::RoomBotRuntime::new(),
                volleys: volley::VolleyLedger::default(),
                munitions: volley::RoomMunitions::default(),
                forces: BTreeMap::new(),
                tethers: crate::arena_tether::RoomTethers::default(),
                charge_rays: combat::charge_ray_runtime::RoomChargeRays::default(),
                piercing_rays: crate::identity::identity_piercing_ray_3104010::PiercingRayAims::default(),
                gravity_guns: crate::arena_gravity_gun::RoomGravityGuns::default(),
                fireguns: crate::arena::combat::firegun::RoomFireguns::default(),
                stage_gatling: None,
                bomb_planes: combat::bomb_plane::RoomBombPlanes::default(),
                quantum: combat::quantum::RoomQuantum::default(),
                shock_projectiles: Vec::new(),
                minelayers: combat::mines::RoomMinelayers::default(),
                emp_projectiles: Vec::new(),
                guide_projectiles: Vec::new(),
                cluster_projectiles: Vec::new(),
                cluster_showroom_energy: crate::identity::identity_cluster_tracker::RoomShowroomEnergy::default(),
                cluster_showroom_target: None,
                copy_tanks: crate::identity::identity_copy_tank::RoomCopyTanks::default(),
                airdefence: crate::identity::identity_airdefence::RoomAirDefence::default(),
                flash_projectiles: Vec::new(),
                balloon_bombs: combat::balloon_bomb::RoomBalloonBombs::default(),
                next_force_id: 1,
                recent_bullets: std::collections::BTreeSet::new(),
                pending_blast: Vec::new(),
                combat_teams: BTreeMap::new(),
                combat_alive: BTreeMap::new(),
                stage_1110_kill: None,
                wave_credits: Vec::new(),
                spec_perms: BTreeMap::new(),
                invisible_visible_until: BTreeMap::new(),
                repair_kits: Vec::new(),
                repairs: BTreeMap::new(),
                repair_blocks: RoomRepairBlocks::default(),
                prepare_barriers: Vec::new(),
                infinite,
                party_build: None,
                party_editor,
                detectors: Vec::new(),
                detector_flights: Default::default(),
                phantom_decoys: Default::default(),
                aero_toggles: Default::default(),
                magnets: crate::arena_magnet::RoomMagnets::default(),
                emp_silence: crate::arena_emp_silence::RoomEmpSilence::default(),
                revive_buffs: Vec::new(),
            },
        );
        id
    }

    /// Move the existing stage world and instantiated plan into one private
    /// room without constructing a second scene or reallocating block GUIDs.
    pub(crate) fn join_trial_world(
        &mut self,
        world: World,
        ticket: MemberId,
        player: Player,
        plan: BlueprintData,
        snapshot: crate::client_gameplay::ClientSnapshot,
        health: BTreeMap<u32, combat::BlockHealth>,
    ) -> RoomId {
        let id = self.insert_room_world(world, 800, 1, None, None);
        let room = self.rooms.get_mut(&id).expect("inserted stage room");
        room.members.insert(ticket, ArenaMember {
            player,
            ready: true,
            entered: true,
            dismantled: false,
            participation: Participation::Combat,
            capture_selection_deadline: None,
            capture_selection_preparing: false,
            repair_plan: plan.clone(),
            respawn_plan: plan.clone(),
            plan,
            snapshot,
            travel: Default::default(),
            last_relayed_physics_frame: None,
            skills: BTreeMap::new(),
            barrels: BTreeMap::new(),
            health,
            shields: crate::combat_shield::OrdinaryShieldLedger::default(),
            protected_until: None,
            beacon: crate::identity_space_beacon::BeaconHistory::default(),
            carried_repair_kit: None,
        });
        id
    }

    pub fn get(&self, id: RoomId) -> Option<&ArenaRoom> {
        self.rooms.get(&id)
    }
    pub fn get_mut(&mut self, id: RoomId) -> Option<&mut ArenaRoom> {
        self.rooms.get_mut(&id)
    }
    pub fn ids(&self) -> Vec<RoomId> {
        self.rooms.keys().copied().collect()
    }
    pub fn join(
        &mut self,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, combat::CombatError> {
        self.join_match(FIRST_ARENA_MATCH_TYPE, ticket, player, plan, catalog)
    }

    /// Join a room scoped to one original match type. Rooms with different
    /// match types never share members or scene instances.
    pub fn join_match(
        &mut self,
        match_type: u16,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, combat::CombatError> {
        self.join_match_with_collision(
            match_type,
            world::DEFAULT_ARENA_COLLISION_ID,
            ticket,
            player,
            plan,
            catalog,
        )
    }

    /// Join with an explicit hero team collision id for the new room's scene.
    pub fn join_match_with_collision(
        &mut self,
        match_type: u16,
        collision_id: u32,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, combat::CombatError> {
        self.join_room(
            match_type,
            collision_id,
            None,
            None,
            None,
            None,
            None,
            ticket,
            player,
            plan,
            catalog,
        )
        .map_err(|_| combat::CombatError)
    }

    /// Apply the current configured capacity to an ordinary match and any
    /// existing instances of the same mode before selecting a room.
    pub fn join_match_with_capacity(
        &mut self,
        match_type: u16,
        collision_id: u32,
        capacity: usize,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, combat::CombatError> {
        self.join_room(
            match_type,
            collision_id,
            None,
            None,
            None,
            None,
            Some(capacity),
            ticket,
            player,
            plan,
            catalog,
        )
        .map_err(|_| combat::CombatError)
    }

    /// Join one player-visible lobby room. An absent capacity keeps the
    /// mode's existing default; infinite arenas use their recovered limit.
    pub fn join_lobby_room(
        &mut self,
        room: &crate::lobby_rooms::LobbyRoom,
        collision_id: u32,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, LobbyJoinError> {
        // Custom rooms already chose their map at Game4830. The fixed 301
        // directory entry keeps its existing ordinary matchmaking behavior.
        let selected_scene = if room.match_type == 602
            || (room.match_type == 301 && crate::lobby_rooms::find_room(room.id).is_none())
        {
            Some(u16::try_from(room.scene_id).map_err(|_| LobbyJoinError::Scene)?)
        } else {
            None
        };
        self.join_room(
            room.match_type,
            collision_id,
            Some(room),
            None,
            selected_scene,
            None,
            None,
            ticket,
            player,
            plan,
            catalog,
        )
    }

    /// Join one per-party editor instance. Party id scopes the room so two
    /// editors for different parties never share a scene.
    pub fn join_party_editor(
        &mut self,
        match_type: u16,
        party_id: u64,
        selected_scene: Option<u16>,
        party_capacity: Option<usize>,
        collision_id: u32,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, LobbyJoinError> {
        self.join_room(
            match_type,
            collision_id,
            None,
            Some(party_id),
            selected_scene,
            party_capacity,
            None,
            ticket,
            player,
            plan,
            catalog,
        )
    }

    fn join_room(
        &mut self,
        match_type: u16,
        collision_id: u32,
        lobby_room: Option<&crate::lobby_rooms::LobbyRoom>,
        party_editor: Option<u64>,
        selected_scene: Option<u16>,
        party_capacity: Option<usize>,
        match_capacity: Option<usize>,
        ticket: MemberId,
        player: Player,
        plan: &StaticBlueprintData,
        catalog: &combat::CombatCatalog,
    ) -> Result<RoomId, LobbyJoinError> {
        let bound_plan = catalog.with_default_skill_plan(plan);
        let scene_plan = instantiate_blueprint(&bound_plan);
        let health = catalog
            .initial_health(crate::blueprints::garage_mode(scene_plan.id), &scene_plan)
            .map_err(|_| LobbyJoinError::Combat)?;
        let requested_capacity = if let Some(lobby) = lobby_room {
            Some(match (lobby.id, match_type, lobby.capacity) {
                (crate::lobby_rooms::LOBBY_ROOM_ID, 0, _) => usize::MAX,
                (_, _, Some(capacity)) => capacity,
                (_, _, None) if crate::arena_infinite::is_infinite_arena(match_type) => {
                    world::arena_room_capacity(match_type).ok_or(LobbyJoinError::Scene)?
                }
                (_, _, None) => usize::MAX,
            })
        } else if party_editor.is_some() {
            party_capacity
        } else {
            match_capacity
        };
        // A private 1201 duel requires exactly two combatants, even when the
        // generic lobby path requests a different capacity.
        let requested_capacity = if match_type == 1201 {
            Some(2)
        } else {
            requested_capacity
        };
        if let Some(capacity) = requested_capacity {
            for room in self.rooms.values_mut().filter(|room| {
                room.match_type == match_type
                    && room.lobby_room_id == lobby_room.map(|lobby| lobby.id)
                    && room.party_editor == party_editor
            }) {
                room.capacity = capacity;
            }
        }
        let social_lobby = match lobby_room {
            Some(lobby) if lobby.id == crate::lobby_rooms::LOBBY_ROOM_ID && match_type == 0 => {
                let id = self.ensure_social_lobby(lobby)?;
                let room = self.rooms.get(&id).ok_or(LobbyJoinError::Scene)?;
                if !room.accepting_entrants
                    || room.members.len() >= room.capacity
                    || room.members.contains_key(&ticket)
                    || room
                        .members
                        .values()
                        .any(|member| member.player.id == player.id)
                {
                    return Err(LobbyJoinError::RoomFull);
                }
                Some(id)
            }
            _ => None,
        };
        if let Some(lobby) = lobby_room
            && lobby.capacity.is_some()
            && !(lobby.id == crate::lobby_rooms::INFINITE_ROOM_ID
                && crate::arena_infinite::is_infinite_arena(match_type))
            && self.rooms.values().any(|room| {
                room.lobby_room_id == Some(lobby.id)
                    && room.accepting_entrants
                    && room.members.len() >= room.capacity
                    && !room.infinite.as_ref().is_some_and(|rules| {
                        rules.phase() == crate::arena_infinite::ArenaPhase::Ended
                    })
            })
        {
            return Err(LobbyJoinError::RoomFull);
        }
        if let Some(party_id) = party_editor
            && self.rooms.values().any(|room| {
                room.party_editor == Some(party_id)
                    && room.match_type == match_type
                    && room.members.len() >= room.capacity
            })
        {
            return Err(LobbyJoinError::RoomFull);
        }
        let prefer_populated = crate::arena_infinite::is_infinite_arena(match_type)
            && party_editor.is_none()
            && lobby_room.is_none_or(|room| room.id == crate::lobby_rooms::INFINITE_ROOM_ID);
        let existing = {
            let mut candidates = self.rooms.iter().filter(|(_, room)| {
                let same_room = match lobby_room {
                    Some(lobby) => {
                        room.lobby_room_id == Some(lobby.id) && room.match_type == match_type
                    }
                    None => {
                        room.lobby_room_id.is_none()
                            && room.party_editor == party_editor
                            && room.match_type == match_type
                    }
                };
                same_room
                    && room.accepting_entrants
                    && room.members.len() < room.capacity
                    && !room.infinite.as_ref().is_some_and(|rules| {
                        rules.phase() == crate::arena_infinite::ArenaPhase::Ended
                    })
                    && !room
                        .members
                        .values()
                        .any(|member| member.player.id == player.id)
            });
            let selected = if prefer_populated {
                candidates.reduce(|best, candidate| {
                    if candidate.1.members.len() > best.1.members.len() {
                        candidate
                    } else {
                        best
                    }
                })
            } else {
                candidates.next()
            };
            selected.map(|(id, _)| *id)
        };
        let id = if let Some(id) = social_lobby.or(existing) {
            id
        } else {
            let scene = if let Some(scene_type) = selected_scene {
                if match_type == 602 {
                    world::capture_scene_for_group(match_type, scene_type, collision_id)
                        .ok_or(LobbyJoinError::Scene)?
                } else if match_type == 301 && lobby_room.is_some() {
                    world::creative_custom_scene_config(scene_type, collision_id)
                        .ok_or(LobbyJoinError::Scene)?
                } else {
                    party_scene(match_type, scene_type, collision_id)
                        .ok_or(LobbyJoinError::Scene)?
                }
            } else {
                match lobby_room {
                    Some(lobby) if lobby.match_type == 0 => {
                        world::lobby_party_scene().ok_or(LobbyJoinError::Scene)?
                    }
                    _ => world::arena_scene_with_collision_id(match_type, collision_id)
                        .ok_or(LobbyJoinError::Scene)?,
                }
            };
            let capacity = if let Some(capacity) = requested_capacity {
                capacity
            } else {
                world::arena_room_capacity(match_type).ok_or(LobbyJoinError::Scene)?
            };
            self.insert_room(
                scene,
                match_type,
                capacity,
                lobby_room.map(|room| room.id),
                party_editor,
            )
        };
        let room = self.rooms.get_mut(&id).unwrap();
        let snapshot = room.world.initial_snapshot();
        room.members.insert(
            ticket,
            ArenaMember {
                player,
                ready: false,
                entered: false,
                dismantled: false,
                participation: if matches!(match_type, 600 | 602 | 603 | 604 | 700) {
                    Participation::Choosing
                } else {
                    Participation::Combat
                },
                capture_selection_deadline: None,
                capture_selection_preparing: false,
                repair_plan: scene_plan.clone(),
                respawn_plan: scene_plan.clone(),
                plan: scene_plan,
                snapshot,
                travel: Default::default(),
                last_relayed_physics_frame: None,
                skills: BTreeMap::new(),
                barrels: BTreeMap::new(),
                health,
                shields: crate::combat_shield::OrdinaryShieldLedger::default(),
                protected_until: None,
                beacon: crate::identity_space_beacon::BeaconHistory::default(),
                carried_repair_kit: None,
            },
        );
        Ok(id)
    }
    /// Prepare a separate scene for the two existing combatants. The caller
    /// owns the commit or must remove the prepared room on failure.
    pub(crate) fn prepare_pk_1201_successor(
        &mut self,
        old_id: RoomId,
        collision_id: u32,
        catalog: &combat::CombatCatalog,
    ) -> Result<(RoomId, [MemberId; 2]), LobbyJoinError> {
        let old = self.rooms.get(&old_id).ok_or(LobbyJoinError::Scene)?;
        if old.match_type != 1201
            || old.scene_id() & 0xff != 36
            || old.members.len() != 2
            || !old.bots.guids().is_empty()
            || old.members.values().any(|member| {
                !member.entered || member.participation != Participation::Combat
            })
        {
            return Err(LobbyJoinError::Scene);
        }
        let lobby_room_id = old.lobby_room_id;
        let party_editor = old.party_editor;
        let capacity = 2;
        let mut prepared = Vec::with_capacity(2);
        for (&ticket, member) in &old.members {
            // A copy replaces repair_plan. The respawn plan retains the
            // player's own selected vehicle and is consumed by this room.
            let original = StaticBlueprintData::from_blueprint(&member.respawn_plan);
            let bound = catalog.with_default_skill_plan(&original);
            let plan = instantiate_blueprint(&bound);
            let health = catalog
                .initial_health(crate::blueprints::garage_mode(plan.id), &plan)
                .map_err(|_| LobbyJoinError::Combat)?;
            prepared.push((ticket, member.player.clone(), plan, health));
        }
        let tickets: [MemberId; 2] = prepared
            .iter()
            .map(|(ticket, _, _, _)| *ticket)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| LobbyJoinError::Scene)?;
        let scene = world::arena_scene_with_collision_id(1201, collision_id)
            .ok_or(LobbyJoinError::Scene)?;
        let new_id = self.insert_room(scene, 1201, capacity, lobby_room_id, party_editor);
        let room = self.rooms.get_mut(&new_id).expect("newly allocated room");
        let snapshot = room.world.initial_snapshot();
        for (ticket, player, plan, health) in prepared {
            room.members.insert(ticket, ArenaMember {
                player,
                ready: false,
                entered: false,
                dismantled: false,
                participation: Participation::Combat,
                capture_selection_deadline: None,
                capture_selection_preparing: false,
                repair_plan: plan.clone(),
                respawn_plan: plan.clone(),
                plan,
                snapshot,
                travel: Default::default(),
                last_relayed_physics_frame: None,
                skills: BTreeMap::new(),
                barrels: BTreeMap::new(),
                health,
                shields: crate::combat_shield::OrdinaryShieldLedger::default(),
                protected_until: None,
                beacon: crate::identity_space_beacon::BeaconHistory::default(),
                carried_repair_kit: None,
            });
        }
        Ok((new_id, tickets))
    }

    pub fn leave(&mut self, id: RoomId, ticket: MemberId) -> Vec<MemberId> {
        let Some(room) = self.rooms.get_mut(&id) else {
            return Vec::new();
        };
        if let Some(member) = room.members.remove(&ticket) {
            // A replacement player must not inherit the first player's score
            // or a half-loaded successor. A transport reconnect keeps its
            // member and never enters this removal path.
            if member.participation == Participation::Combat
                && let Some(round) = room.pk_1201_round.as_mut()
            {
                use crate::identity::identity_pk_1201_round_core::ObservationState;
                if round.step > 1 || !matches!(round.state, ObservationState::Preparing(None)) {
                    room.accepting_entrants = false;
                    if !matches!(round.state, ObservationState::Ended) {
                        round.invalidate();
                    }
                }
            }
            room.fireguns.clear_owner(ticket);
            room.bomb_planes.clear(ticket);
            room.piercing_rays.clear_member(ticket);
            room.invalidate_life(member.player.id.get() as u64);
            if let Some(rules) = room.infinite.as_mut() {
                rules.remove_member(member.player.id.get() as u64);
            }
            for force in room
                .forces
                .values_mut()
                .filter(|force| force.owner == ticket)
            {
                force.ended_at.get_or_insert(member.snapshot.frame_cnt);
            }
        }
        let members = room
            .members
            .iter()
            .filter(|(_, member)| member.entered)
            .map(|(id, _)| *id)
            .collect();
        let persistent_lobby =
            room.lobby_room_id == Some(crate::lobby_rooms::LOBBY_ROOM_ID) && room.match_type == 0;
        if room.members.is_empty() && !persistent_lobby {
            let scene_group = (room.scene_id() & 0xFF) as u16;
            let held_scene_geometry = room.geometry.is_some();
            self.rooms.remove(&id);
            if held_scene_geometry {
                if let Some(cache) = self.scene_geometry.as_mut() {
                    cache.release(scene_group);
                }
            }
        }
        members
    }

    /// Advances every infinite-arena room. Returns the frames each room
    /// produced; the identity layer owns delivery and sequencing.
    pub fn tick_infinite(&mut self, now: f64) -> Vec<(RoomId, crate::arena_infinite::ArenaTick)> {
        self.rooms
            .iter_mut()
            .filter_map(|(id, room)| {
                let rules = room.infinite.as_mut()?;
                let tick = rules.tick(now);
                (!tick.frames.is_empty() || !tick.revivals.is_empty() || tick.ended)
                    .then_some((*id, tick))
            })
            .collect()
    }
}

/// Conservative planar overlap for two occupied grid envelopes. 612 robots
/// can settle to different ground heights, so vertical separation at entry is
/// not sufficient to keep their hulls apart.
fn hunt_spawn_overlaps(
    a: crate::arena_geometry::MovingTankBody,
    b: crate::arena_geometry::MovingTankBody,
    margin: f32,
) -> bool {
    [0, 2].into_iter().all(|axis| {
        let separation =
            (a.position[axis] + a.bounds.center[axis] - b.position[axis] - b.bounds.center[axis])
                .abs();
        separation < a.bounds.half_extents[axis] + b.bounds.half_extents[axis] + margin
    })
}

/// Choose a private 612 robot pose derived from the existing entrance offsets.
/// Five support rays and horizontal line samples use the room's own exported
/// model triangles; they do not claim to reconstruct native collision shapes.
pub(crate) fn choose_hunt_spawn(
    geometry: Option<&crate::arena_geometry::ArenaGeometry>,
    initial: crate::client_gameplay::ClientSnapshot,
    bounds: crate::arena_geometry::CollisionBounds,
    occupied: &[crate::arena_geometry::MovingTankBody],
    offsets: &[[f32; 3]],
    preferred: usize,
    motion: crate::arena_geometry::BotGeometryBody,
) -> Option<crate::client_gameplay::ClientSnapshot> {
    let geometry = geometry?;
    if offsets.is_empty()
        || !bounds
            .center
            .iter()
            .chain(bounds.half_extents.iter())
            .all(|v| v.is_finite())
        || bounds.half_extents.iter().any(|v| *v <= 0.0)
    {
        return None;
    }
    let known = geometry.known_bounds();
    let skin = motion.motion.skin.max(0.0);
    for ring in 1..=32 {
        for index in 0..offsets.len() {
            let offset = offsets[(preferred + index) % offsets.len()];
            let mut proposed = initial;
            proposed.pos[0] += offset[0] * ring as f32;
            proposed.pos[2] += offset[2] * ring as f32;
            let candidate = crate::arena_geometry::MovingTankBody {
                position: proposed.pos,
                bounds,
            };
            if occupied
                .iter()
                .any(|other| hunt_spawn_overlaps(candidate, *other, skin))
            {
                continue;
            }
            let low = std::array::from_fn::<_, 3, _>(|axis| {
                proposed.pos[axis] + bounds.center[axis] - bounds.half_extents[axis]
            });
            let high = std::array::from_fn::<_, 3, _>(|axis| {
                proposed.pos[axis] + bounds.center[axis] + bounds.half_extents[axis]
            });
            if (0..3).any(|axis| low[axis] < known.min[axis] || high[axis] > known.max[axis]) {
                continue;
            }
            let corners = [
                [low[0] + skin, low[2] + skin],
                [high[0] - skin, low[2] + skin],
                [high[0] - skin, high[2] - skin],
                [low[0] + skin, high[2] - skin],
            ];
            let center = [
                proposed.pos[0] + bounds.center[0],
                proposed.pos[2] + bounds.center[2],
            ];
            if corners.iter().chain(std::iter::once(&center)).any(|point| {
                geometry
                    .ground_under([point[0], high[1], point[1]])
                    .is_none_or(|ground| {
                        ground + skin >= low[1]
                            || low[1] - ground > crate::world::SPAWN_SNAP_DISTANCE
                    })
            }) {
                continue;
            }
            let unobstructed = [low[1] + skin, (low[1] + high[1]) * 0.5, high[1] - skin]
                .into_iter()
                .all(|height| {
                    [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2), (1, 3)]
                        .into_iter()
                        .all(|(a, b)| {
                            geometry.line_of_sight(
                                [corners[a][0], height, corners[a][1]],
                                [corners[b][0], height, corners[b][1]],
                            ) == Some(true)
                        })
                });
            if !unobstructed {
                continue;
            }
            let accepted =
                match geometry.resolve_motion(motion.capsule, &initial, &proposed, motion.motion) {
                    Ok(Some(accepted)) => accepted,
                    Ok(None) => continue,
                    Err(error) => {
                        eprintln!("612 bot spawn geometry query failed: {error}");
                        return None;
                    }
                };
            if (0..3).all(|axis| (accepted.pos[axis] - proposed.pos[axis]).abs() < 0.01) {
                return Some(proposed);
            }
        }
    }
    None
}

/// Allocate scene GUIDs once, independently of the persistent garage record.
pub fn instantiate_blueprint(plan: &StaticBlueprintData) -> BlueprintData {
    BlueprintData {
        id: plan.id,
        name: plan.name.clone(),
        painting_plans: plan.painting_plans.clone(),
        plan: plan
            .plan
            .iter()
            .map(|block| BlueprintBlock {
                id: world::next_entity_guid(),
                block_type: block.block_type,
                rotation: block.rotation,
                position: block.position.clone(),
            })
            .collect(),
        skill_plan: plan.skill_plan.clone(),
        skin_plans: plan.skin_plans.clone(),
        decal_plans: plan.decal_plans.clone(),
        trumpet_plans: plan.trumpet_plans.clone(),
    }
}

/// Decode the inert recovered type/position/orientation triples at startup.
pub fn starter_from_recovered_preset(
    input: &[u8],
) -> Result<StaticBlueprintData, serde_json::Error> {
    #[derive(serde::Deserialize)]
    struct Block {
        #[serde(rename = "type")]
        block_type: u32,
        pos: Vec<i16>,
        rot: u8,
    }
    #[derive(serde::Deserialize)]
    struct Preset {
        plan: Vec<Block>,
    }
    let preset: Preset = serde_json::from_slice(input)?;
    Ok(StaticBlueprintData {
        id: STARTER_BLUEPRINT_ID,
        name: "初始战车".as_bytes().to_vec(),
        painting_plans: Vec::new(),
        plan: preset
            .plan
            .into_iter()
            .map(|block| trial_messages::StaticBlueprintBlock {
                block_type: block.block_type,
                rotation: block.rot,
                position: block.pos,
            })
            .collect(),
        skill_plan: Vec::new(),
        skin_plans: Vec::new(),
        decal_plans: Vec::new(),
        trumpet_plans: Vec::new(),
    })
}


