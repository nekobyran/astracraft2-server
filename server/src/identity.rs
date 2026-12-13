//! Local auth -> login -> game identity lifecycle.
//! Wire frames are plaintext here; the caller owns Transport encryption.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::arena_chat::{ArenaChat, ArenaMember};
use crate::arena_skills;
use crate::combat_skill_effects::{Reapply, SkillEffectSpec, SkillParams, SkillRow};
use crate::combat_skill_runtime::{CombatSkillRuntime, SkillBlock, SkillRuntimeError};
use crate::combat_status::{BuffSkill, TeamScope};
use crate::fields;
use crate::live_snapshot::{AdminCommand, CommandResult, LiveState};
use crate::login_messages::{self, NtpReplyInit, ShakeHandSucc};
use crate::party::{CircuitBlock, PartyCircuit, PartyItem, PartyRecord, PartyStore};
use crate::penalty_gate::{self, PenaltyGate};
use crate::players::{
    PartyEditorRecord, PlayerCredential, PlayerId, PlayerStore, PlayerStoreError,
};
use crate::session::Channel;
use crate::shop_gifts::{GiftShopError, GiftShopRequest, ShopGiftCatalog};
use crate::social::{Outbound, SocialHub, SocialProfile};
use crate::voice::{VoiceError, VoiceHub, VoiceRoomConfig};
use crate::wire::{self, ClearFrame};

/// Recovered `share_const.DMG_SRC_CIRCLE_OF_POISON`.
const DMG_SRC_CIRCLE_OF_POISON: u16 = 12;
/// Native preparation window used by the 3v3 capture rows.
const CAPTURE_SELECTION_SECONDS: f64 = 10.0;

#[path = "modes/mod.rs"]
pub(crate) mod modes;

#[path = "identity_party.rs"]
mod identity_party;
#[path = "identity_party_test_garage.rs"]
mod identity_party_test_garage;

#[path = "identity_lobby.rs"]
mod identity_lobby;

#[path = "identity_match_team.rs"]
mod identity_match_team;

#[path = "identity_relation_checks.rs"]
mod identity_relation_checks;
#[path = "identity_room_actions.rs"]
mod identity_room_actions;
#[path = "identity_infinite_bots.rs"]
mod identity_infinite_bots;
#[path = "identity_private_actions.rs"]
mod identity_private_actions;

#[path = "identity_projection_combat.rs"]
mod identity_projection_combat;

#[path = "combat_toggle.rs"]
mod combat_toggle;

#[path = "identity_arena_control.rs"]
mod identity_arena_control;
#[path = "identity_guided_missile.rs"]
mod identity_guided_missile;
#[path = "identity_guided_missile_motion.rs"]
mod identity_guided_missile_motion;
#[path = "identity_native_physics_qa.rs"]
mod identity_native_physics_qa;
#[path = "identity_passive_melee.rs"]
mod identity_passive_melee;
#[path = "identity_charge_ray.rs"]
mod identity_charge_ray;
#[path = "identity_piercing_ray_3104010.rs"]
pub(crate) mod identity_piercing_ray_3104010;
#[path = "identity_smoke_11030.rs"]
mod identity_smoke_11030;
#[path = "identity_pk_1201_guard.rs"]
mod identity_pk_1201_guard;
#[path = "identity_pk_1201_round_core.rs"]
pub(crate) mod identity_pk_1201_round_core;
#[path = "identity_pk_1201_round_wire.rs"]
mod identity_pk_1201_round_wire;
#[path = "identity_pk_1201_round_dispatch.rs"]
mod identity_pk_1201_round_dispatch;
#[path = "identity_pk_1201_successor.rs"]
mod identity_pk_1201_successor;
#[path = "identity_pk_1201_scene.rs"]
mod identity_pk_1201_scene;
#[path = "identity_nightingale_1011.rs"]
mod identity_nightingale_1011;
#[path = "identity_firegun.rs"]
mod identity_firegun;
#[path = "identity_gatling.rs"]
pub(crate) mod identity_gatling;
#[path = "identity_bomb_plane.rs"]
mod identity_bomb_plane;
#[path = "identity_quantum.rs"]
mod identity_quantum;
#[path = "identity_shock.rs"]
mod identity_shock;
#[path = "identity_mines.rs"]
mod identity_mines;
#[path = "identity_emp_trap.rs"]
mod identity_emp_trap;
#[path = "identity_guide_3604010.rs"]
pub(crate) mod identity_guide_3604010;
#[path = "identity_cluster_tracker.rs"]
pub(crate) mod identity_cluster_tracker;
#[path = "identity_cluster_showroom_target.rs"]
pub(crate) mod identity_cluster_showroom_target;
#[path = "identity_copy_tank.rs"]
pub(crate) mod identity_copy_tank;
#[path = "identity_airdefence.rs"]
pub(crate) mod identity_airdefence;
#[path = "identity_bombardment.rs"]
mod identity_bombardment;
#[path = "identity_flash.rs"]
pub(crate) mod identity_flash;
#[path = "identity_frost.rs"]
mod identity_frost;
#[path = "identity_healer.rs"]
mod identity_healer;
#[path = "identity_light_box.rs"]
mod identity_light_box;
#[path = "identity_detector_dispatch.rs"]
mod identity_detector_dispatch;
#[path = "identity_data_storage_phase.rs"]
mod identity_data_storage_phase;
#[path = "identity_phantom_decoy.rs"]
pub(crate) mod identity_phantom_decoy;
#[path = "identity_phantom_dispatch.rs"]
mod identity_phantom_dispatch;
#[path = "identity_balloon_bomb.rs"]
mod identity_balloon_bomb;
#[path = "identity_remote_bomb.rs"]
mod identity_remote_bomb;
#[path = "identity_bot_skill_emitters.rs"]
mod identity_bot_skill_emitters;
#[path = "identity_gravity_gun.rs"]
mod identity_gravity_gun;
#[path = "identity_magnet.rs"]
mod identity_magnet;
#[path = "identity_football_garage.rs"]
mod identity_football_garage;
#[path = "identity_tether.rs"]
mod identity_tether;

#[path = "identity_moments.rs"]
mod identity_moments;

#[path = "identity_moments_social.rs"]
pub(crate) mod identity_moments_social;

#[path = "identity_repair.rs"]
mod identity_repair;

#[path = "identity_garage.rs"]
mod identity_garage;

#[path = "identity_stage_editor.rs"]
mod identity_stage_editor;
#[path = "identity_stage_1011.rs"]
mod identity_stage_1011;
#[path = "identity_stage_1230.rs"]
mod identity_stage_1230;
#[path = "identity_stage_battle.rs"]
mod identity_stage_battle;
#[path = "identity_stage_gatling.rs"]
pub(crate) mod identity_stage_gatling;
#[path = "identity_stage_1012.rs"]
mod identity_stage_1012;
#[path = "identity_stage_1030.rs"]
mod identity_stage_1030;
#[path = "identity_stage_1110.rs"]
mod identity_stage_1110;

#[path = "identity_player_detail.rs"]
mod identity_player_detail;

use identity_guided_missile::{GuidedEnd, GuidedMissileTracker, GuidedMotion};
use identity_lobby::LobbyRoomReturn;

/// Routing identifiers and startup private-account policy data.
pub struct IdentityConfig {
    pub login_group_id: u32,
    pub login_ip: String,
    pub login_port: u32,
    pub game_index: u32,
    pub gateway_ip: String,
    pub gateway_port: i32,
    pub starter_blueprint: crate::trial_messages::StaticBlueprintData,
    pub private_trials: crate::stages::PrivateTrialCatalog,
    pub combat: crate::arena::combat::CombatCatalog,
    /// Hero team collision id carried by the arena scene entry.
    pub arena_collision_id: u32,
}

type ArenaOwnFrames = Vec<Vec<u8>>;
type ArenaDeliveries = Vec<(crate::arena::MemberId, Vec<Vec<u8>>)>;

/// `tank_cid` values from info_theme_shop_detail. The original client sends
/// this when opening a shop vehicle's training/drive preview.
const TEST_DRIVE_TANK_CIDS: &[u32] = &[
    55611, 55612, 55613, 55614, 55615, 55616, 55617, 55618, 55619, 55620, 55621, 55622, 55623,
    55624, 55625, 55626, 55627, 55628, 55629, 55630, 55631, 55632, 55633, 55634, 55635, 55636,
    55637, 55638, 55639, 55640, 55641, 55644, 55645, 55646, 55647, 55648, 55649, 55650, 55651,
    55652, 55653, 55654, 55655, 55656, 55657, 55658, 55659,
];
/// `info_gameplay_3v3_training.init_tanks`.
const TUTORIAL_3V3_TANKS: &[u32] = &[62021, 62022, 62023];
/// A connected player is re-read from SQLite periodically instead of once per
/// input frame; disabling an account still takes effect within this interval.
const PLAYER_ENABLED_RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Play time reaches SQLite at most once per this interval, plus one flush
/// when the transport closes. Heartbeats and room ticks share the same clock.
const PLAY_TIME_FLUSH_SECONDS: u64 = 30;
/// Private-server policy: a transport loss while a player occupies a lobby
/// room or arena member seat keeps that room state for five minutes so the
/// game client can resume the same room. This is not a recovered
/// original-server timeout.
const ROOM_DISCONNECT_GRACE: Duration = Duration::from_secs(300);
#[derive(Debug)]
pub enum IdentityError {
    InvalidAuthInfo,
    InvalidCredential,
    AccountExists,
    RegistrationInviteRequired,
    InvalidRegistrationInvite,
    PlayerDisabled,
    InvalidTicket,
    WrongPhase,
    Protocol,
    Store(PlayerStoreError),
    Social(crate::social::SocialError),
    Random,
    Clock,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidAuthInfo => "expected local authentication JSON",
            Self::InvalidCredential => "invalid local credential",
            Self::AccountExists => "account is already registered",
            Self::RegistrationInviteRequired => "registration invitation required",
            Self::InvalidRegistrationInvite => "invalid registration invitation",
            Self::PlayerDisabled => "local player is disabled",
            Self::InvalidTicket => "invalid or consumed ticket",
            Self::WrongPhase => "message is invalid in this connection phase",
            Self::Protocol => "malformed or unsupported protocol message",
            Self::Store(_) => "local player storage error",
            Self::Social(_) => "social service error",
            Self::Random => "OS randomness unavailable",
            Self::Clock => "system time unavailable",
        };
        f.write_str(message)
    }
}

impl std::error::Error for IdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Social(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    AuthAwaitVerify,
    AuthAwaitInviteCode,
    AuthVerified,
    AuthLoginIssued,
    LoginAwaitVersion,
    LoginAwaitTicket,
    LoginAwaitChar,
    LoginGameIssued,
    GameAwaitConnect,
    GameLoading,
    GameConnected,
}

/// Authentication state belongs to one TCP connection, never the listener.
pub struct ConnectionState {
    channel: Channel,
    phase: Phase,
    player: Option<PlayerId>,
    game_binding: Option<GameBinding>,
    /// IP the client declared in its native verify-version message. The game
    /// sockets are separate transports, so this survives the Auth->Login
    /// hand-off through the issued ticket.
    client_ip: Option<IpAddr>,
    /// Real TCP peer address owned by the runtime. It is preferred over the
    /// client-declared `raw_ip` for every ban and login gate.
    peer_ip: Option<IpAddr>,
    /// `s_verify_sdk` body held while the panel's invite-code gate is open.
    pending_auth: Option<Vec<u8>>,
    pending_login_invite: Option<String>,
    pending_auth_ticket: Option<[u8; 32]>,
    invite_attempts: u8,
    outbox: std::sync::Arc<crate::outbox::Outbox>,
}

#[derive(Clone, Copy)]
struct GameBinding {
    ticket: [u8; 32],
    generation: u64,
}

#[derive(Clone, Copy)]
struct RetainedRoom {
    room_id: Option<u64>,
    until: Instant,
}

#[derive(Clone, Copy)]
enum FreshRoomResume {
    Waiting(u64),
    Arena(crate::arena::RoomId),
}

/// Exact superseded scenes for one actual 1201 room transition.
#[derive(Clone, Copy)]
enum Pk1201Handoff {
    Loading { old_scene: u64 },
    Leaving { old_scene: u64, superseded_scene: u64 },
}

impl Pk1201Handoff {
    fn is_stale_ack(self, scene: u64) -> bool {
        match self {
            Self::Loading { old_scene } => scene == old_scene,
            Self::Leaving { old_scene, superseded_scene } => {
                scene == old_scene || scene == superseded_scene
            }
        }
    }
}

/// Persists across TCP transports. Only a binding's current generation may act.
struct GameSession {
    player: PlayerId,
    ticket: [u8; 32],
    /// Current client reconnect credential; the room's internal ticket stays stable.
    connection_ticket: [u8; 32],
    /// Client address carried by the game ticket; used for IP-ban rechecks.
    client_ip: Option<IpAddr>,
    outbox: Option<std::sync::Arc<crate::outbox::Outbox>>,
    phase: Phase,
    generation: u64,
    next_sequence: u32,
    engine_version: Option<u32>,
    last_client_sequence: u32,
    last_client_confirmed: u32,
    enabled_checked_at: Instant,
    /// Start of the unreported online-time segment.
    online_clock: Instant,
    /// Whole seconds already credited to online-time activities.
    online_seconds: u64,
    /// Start of the untallied play-time segment. The persisted total lives in
    /// `players.play_seconds`; reconnects rebase this clock instead of
    /// resetting the total.
    play_clock: Instant,
    unconfirmed: BTreeMap<u32, ClearFrame>,
    /// Scene the client is currently in for this session.
    scene_id: u64,
    physics_heartbeat: Option<identity_arena_control::ScenePhysicsHeartbeat>,
    /// Active first-stage trial; `None` while in the lobby.
    trial: Option<crate::trial::TrialState>,
    /// Active arena room for this session, if the client requested one.
    arena: Option<crate::arena::RoomId>,
    leaving_arena: bool,
    /// Set when the current transport closes; cleared by a successful Game12
    /// rebind. This is also used by sessions that own no room seat.
    disconnected_at: Option<Instant>,
    /// Present only when the transport closed while this session owned a room
    /// seat. Tick expiry reads this field and never probes SQLite per session.
    retained_room: Option<RetainedRoom>,
    /// A fresh login loads the lobby before returning to this existing room.
    fresh_room_resume: Option<FreshRoomResume>,
    retired_combat: Option<crate::arena::combat::RetiredCombat>,
    pk_1201_handoff: Option<Pk1201Handoff>,
    creative_garage: Option<u32>,
    /// `4880 s_tutorial_3v3_choose_init_tank`; applied to match type 603.
    tutorial_tank: Option<u32>,
    /// One Game4657 shop-preview choice, used only for the following room.
    shop_test_drive_tank: Option<u32>,
    /// Party whose native circuit editor this session is inside.
    party_editor: Option<u64>,
    /// A room operation to finish after the next lobby scene ACK.
    lobby_room_return: Option<LobbyRoomReturn>,
}

impl ConnectionState {
    pub fn new(channel: Channel) -> Self {
        let phase = match channel {
            Channel::Auth => Phase::AuthAwaitVerify,
            Channel::Login => Phase::LoginAwaitVersion,
            Channel::Game => Phase::GameAwaitConnect,
        };
        Self {
            channel,
            phase,
            player: None,
            game_binding: None,
            client_ip: None,
            peer_ip: None,
            pending_auth: None,
            pending_login_invite: None,
            pending_auth_ticket: None,
            invite_attempts: 0,
            outbox: std::sync::Arc::new(crate::outbox::Outbox::new()),
        }
    }

    pub fn player_id(&self) -> Option<PlayerId> {
        self.player
    }

    /// Login-time client address, when the native verify message carried one.
    pub fn client_ip(&self) -> Option<IpAddr> {
        self.client_ip
    }

    /// Runtime hook: record the accepted socket's peer address.
    pub fn set_peer_ip(&mut self, ip: IpAddr) {
        self.peer_ip = Some(ip);
    }

    pub fn peer_ip(&self) -> Option<IpAddr> {
        self.peer_ip
    }

    pub fn outbox(&self) -> std::sync::Arc<crate::outbox::Outbox> {
        std::sync::Arc::clone(&self.outbox)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TicketStage {
    Auth,
    Login,
    Game { login_id: u64, game_index: u32 },
}

#[derive(Clone, Copy)]
struct TicketGrant {
    player: PlayerId,
    stage: TicketStage,
    client_ip: Option<IpAddr>,
}

/// Shared across all three listeners under the caller's synchronization lock.
/// Ticket and credential bytes deliberately have no Debug representation.
pub struct IdentityCore {
    store: PlayerStore,
    config: IdentityConfig,
    world: crate::world::World,
    catalog: crate::catalog::Catalog,
    shop_gifts: ShopGiftCatalog,
    rooms: crate::arena::RoomRegistry,
    match_teams: identity_match_team::MatchTeams,
    private_actions: identity_private_actions::PrivateActions,
    private_kicks: Vec<identity_private_actions::Kick>,
    infinite_bot_wait: BTreeMap<crate::arena::RoomId, identity_infinite_bots::InfiniteBotWait>,
    /// 600/612 state machines keyed by the arena room id. The 700 family keeps
    /// its existing `ArenaRoom::infinite` ownership.
    mode_matches: BTreeMap<crate::arena::RoomId, modes::ModeMatch>,
    /// Ice walls, deployed turrets and builder cells placed by player skills.
    /// Kept outside `ArenaRoom` so the skill line owns only this container.
    skill_placements: BTreeMap<crate::arena::RoomId, crate::arena_skills::PlacedSkills>,
    projection_schedule: identity_projection_combat::ProjectionSchedule,
    /// Room-scoped 324/325 buff state. `buff_status` owns the lifecycle;
    /// `origins` remembers which skill block has to clear it on 1036/leave.
    combat_buffs: BTreeMap<crate::arena::RoomId, RoomCombatBuffs>,
    /// Game3042 teammate teleports still playing their native aircraft
    /// timeline (340 spawn, 341 rope, 343 fly, 342 finish, 344 sync).
    teleport_flights: BTreeMap<crate::arena::RoomId, Vec<TeleportFlight>>,
    /// Missiles already announced with Game1037/Game377, keyed by room and
    /// bullet id. A member entering while one is still flying receives the
    /// same pair, which the room's private volley ledger cannot hand out.
    aoi_missiles: BTreeMap<crate::arena::RoomId, RoomMissiles>,
    /// Last settled Game3049 hit per room, player and reported gun block type.
    /// Auto-gun rows carry `interval: -1`, so the service window falls back to
    /// the recovered family cadence or the documented 0.25 s compatibility
    /// value instead of trusting the client's own timer.
    auto_gun_last_hit: BTreeMap<(crate::arena::RoomId, u64, u32), Instant>,
    /// Game3023 has no bullet id, so shield hits are gated per firing weapon.
    /// Keying by target block would let one weapon skip its interval by
    /// alternating between shield blocks. The interval comes from the firing
    /// row; without one no gate is invented.
    shield_hit_last: BTreeMap<(crate::arena::RoomId, u64, u32), Instant>,
    /// One diagnostic line per room/player/gun/reason, so a malformed auto-gun
    /// report cannot flood stderr while still naming every distinct refusal.
    auto_gun_notes: BTreeSet<(crate::arena::RoomId, u64, u32, &'static str)>,
    /// One interval of Game1028 poses per sender. Relay only its last pose,
    /// and pass the interval to the passive contact check once per room tick.
    pending_physics: BTreeMap<
        crate::arena::RoomId,
        BTreeMap<crate::arena::MemberId, identity_passive_melee::PendingPhysics>,
    >,
    tickets: BTreeMap<[u8; 32], TicketGrant>,
    /// `None` is a session temporarily taken for a frame handler. Keeping the
    /// slot allocated avoids rebuilding a `BTreeMap` node for every message.
    game_sessions: BTreeMap<[u8; 32], Option<GameSession>>,
    native_physics_qa: Option<identity_native_physics_qa::NativePhysicsQa>,
    bot_blueprint_account: u32,
    bot_blueprint_garage_mode: u32,
    /// Test-only legacy template override. Production always resolves the
    /// unified original row-90 plan.
    #[cfg(test)]
    bot_template_override: Option<crate::trial_messages::StaticBlueprintData>,
    arena_bot_count: usize,
    bot_preferred_distance: f32,
    bot_distance_tolerance: f32,
    arena_geometry: std::sync::Arc<crate::arena_geometry::ArenaGeometry>,
    /// Per-scene ground samples; empty keeps the previous plane behaviour.
    scene_ground: crate::scene_ground::SceneGroundIndex,
    social: Option<SocialHub>,
    moments: Option<identity_moments::MomentsStore>,
    remote_bombs: identity_remote_bomb::RemoteBombSchedule,
    bombardments: identity_bombardment::BombardmentSchedule,
    arena_chat: ArenaChat,
    /// Real admin-panel mutes and bans, read from `player_penalties`.
    penalties: std::sync::Arc<PenaltyGate>,
    voice: VoiceHub,
    /// Shared SQLite state for the player-visible lobby rooms. Present in the
    /// running server; unit tests may omit it when they only exercise the
    /// in-memory arena registry.
    lobby: Option<crate::lobby_rooms::LobbyStore>,
    /// Room watch seats. Their `Participation::Observing` marker deliberately
    /// stays separate from the death-observer path.
    capture_spectators: crate::capture_spectator::SpectatorRegistry,
    /// Rooms whose native spectator settle packet was already sent.
    spectator_settled: BTreeSet<crate::arena::RoomId>,
    /// Party editor records are mirrored here after every wire request.
    parties: PartyStore,
    /// Bounded admin-facing live state and `work/live` command bridge.
    live: LiveState,
    /// Parsed 3041 side data; the native skill frame remains unchanged.
    skill_extras: BTreeMap<SkillExtraKey, SkillExtraParams>,
    /// Admin-backed client data: products, activities, notices, reports and
    /// room invitations. `None` when the runtime did not supply the database.
    client: Option<crate::client_notice::ClientData>,
    /// Rooms whose match-completion activity event was already recorded.
    activity_settled: BTreeSet<crate::arena::RoomId>,
    /// Last wall-clock sample used to advance ordinary-shield recovery.
    shield_pool_tick: Option<Instant>,
    /// Last Game379 cooldown flag per room/tank/block. The original frame only
    /// publishes the recovery edge (`in_cd=0`), so the room tick reports a
    /// flip instead of one frame per tick.
    weapon_cd_gate: BTreeMap<(crate::arena::RoomId, u64, u64), bool>,
    /// Last Game371 readiness per room/tank. A never-ready -> ready flip is
    /// broadcast again; the entry snapshot is produced separately.
    ult_ready_gate: BTreeMap<(crate::arena::RoomId, u64), bool>,
    /// Scene ACKs that still owe their Game323/371/392 entry snapshot. The ACK
    /// runs with the session taken out of `game_sessions`, so the snapshot is
    /// delivered on the next room tick instead of inside the ACK body.
    entry_state_pending: BTreeSet<(crate::arena::RoomId, crate::arena::MemberId)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SkillExtraKey {
    room: crate::arena::RoomId,
    guid: u64,
    block: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SkillExtraParams {
    target_list: Vec<u64>,
    button_aggregate: Option<serde_json::Value>,
    skill: Option<serde_json::Value>,
    tank_speed: Option<f32>,
    source_format: Option<&'static str>,
}

/// One Game3042 teammate teleport still playing out. The native client only
/// animates the aircraft it is told about, so the server owns the
/// `info_teleport_const` timeline: 3 s approach, 1.3 s rope, then the pull-up
/// and 5 s leave.
struct TeleportFlight {
    requester: crate::arena::MemberId,
    /// Player guid carried by every frame (`palyer_guid` / `player_id`).
    player: u64,
    aircraft: u64,
    dst: [f32; 3],
    /// Next aircraft frame: 341 rope, 343 fly or 342 finish.
    next_message: u16,
    next_phase: u8,
    due: Instant,
}

/// One in-flight missile of a room: the launcher facts Game3030 reported plus
/// the newest Game3031 pose. This is the source of the Game377 body and of the
/// catch-up pair a mid-match entry receives.
#[derive(Clone, Debug, PartialEq)]
struct AoiMissile {
    owner: u64,
    bullet_id: u64,
    weapon: u32,
    launcher: u64,
    pos: [f32; 3],
    rot: [f32; 4],
    action: Vec<u8>,
    action_obj: Vec<u8>,
    motion: Option<identity_guided_missile_motion::MissileMotion>,
}

/// Bullets kept per room for a mid-match Game377 replay. An explosion removes
/// the entry, so this only caps the leak of clients that never report 3032.
const AOI_RETAINED_MISSILES: usize = 64;

#[derive(Default)]
struct RoomMissiles {
    replay: BTreeMap<u64, AoiMissile>,
    guided: GuidedMissileTracker,
}

/// One active buff slot and the skill block that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RoomBuffKey {
    target: u64,
    type_id: u32,
    skin_type: u32,
}

#[derive(Clone, Copy, Debug)]
struct RoomBuffOrigin {
    source: u64,
    block_guid: u64,
}

struct RoomCombatBuffs {
    /// The single owner of room buff state. Every 324/325/394 body, phase and
    /// reconcile comes from this runtime; there is no second buff engine.
    runtime: CombatSkillRuntime,
    origins: BTreeMap<RoomBuffKey, RoomBuffOrigin>,
    /// Persistent two-phase states such as `skill_light_box`. These are
    /// deliberately separate from the timed B1 runtime: they end on the
    /// native remove action, not on `persist_time`.
    toggles: combat_toggle::ToggleEngine,
    /// Skill families already reported as blocked for this room. Keeping this
    /// set prevents one held HUD button from filling the log every frame.
    blocked: BTreeSet<&'static str>,
    last_tick: f64,
}

impl RoomCombatBuffs {
    fn new(now: f64) -> Self {
        Self {
            runtime: CombatSkillRuntime::new(),
            origins: BTreeMap::new(),
            toggles: combat_toggle::ToggleEngine::new(),
            blocked: BTreeSet::new(),
            last_tick: now,
        }
    }
}

struct CombatBuffCast {
    source: u64,
    /// Every participant this cast lands on, as (guid, team).
    targets: Vec<(u64, u32)>,
    skin_type: u32,
    block_guid: u64,
    spec: SkillEffectSpec,
}

enum CombatBuffDecision {
    Apply(CombatBuffCast),
    Blocked {
        skill: &'static str,
        reason: &'static str,
    },
}

/// Fields copied from `info_skill` that `arena_combat::SkillConfig` does not
/// retain. Source: `ReferenceData/stage-entry-20261030/
/// combat-runtime-catalog-20261031.json`, keys listed below. No numeric
/// intensity or damage is present in any of these rows.
#[derive(Clone, Copy)]
struct RecoveredBuffTiming {
    skill: BuffSkill,
    persist_time: f32,
    target_radius: Option<f32>,
    blocked: Option<&'static str>,
}

fn recovered_buff_timing(weapon_type_id: u32) -> Option<RecoveredBuffTiming> {
    let timing = |skill, persist_time, target_radius, blocked| {
        Some(RecoveredBuffTiming {
            skill,
            persist_time,
            target_radius,
            blocked,
        })
    };
    match weapon_type_id {
        3411010 => timing(
            BuffSkill::Frost,
            3.0,
            None,
            Some("no recovered radius/target field"),
        ),
        1011 | 11030 | 11031 | 4011032 => timing(
            BuffSkill::Smoke,
            2.0,
            None,
            Some("no recovered smoke radius field"),
        ),
        11010 => timing(BuffSkill::Camouflage, 10.0, None, None),
        11011 => timing(BuffSkill::Camouflage, 12.0, None, None),
        1011010 => timing(BuffSkill::Camouflage, 5.0, None, None),
        4011012 => timing(BuffSkill::Camouflage, 14.0, None, None),
        1071 => timing(BuffSkill::Phantom, 1.0, None, None),
        11040 => timing(BuffSkill::Phantom, 2.0, None, None),
        11041 => timing(BuffSkill::Phantom, 2.0, None, None),
        1011040 => timing(BuffSkill::Phantom, 2.0, None, None),
        4011042 => timing(BuffSkill::Phantom, 3.0, None, None),
        1031 => timing(BuffSkill::Healer, 0.6, None, None),
        1204060 | 2013020 => timing(BuffSkill::Healer, 0.6, None, None),
        2013022 | 2013023 => timing(
            BuffSkill::Healer,
            0.6,
            None,
            Some("no recovered info_buff row"),
        ),
        3411020 | 3411021 => timing(BuffSkill::Magnet, 7.0, None, None),
        1204050 | 1204051 | 2013010 | 2013012 | 2013013 => {
            timing(BuffSkill::BlackHole, 0.5, Some(50.0), None)
        }
        _ => return None,
    }
}

/// Official 324 `type_id` for a cast. The original `info_buff` key is preferred
/// (the client reads `info_buff.DATA[type_id]` directly), with the
/// `addbuff_<skill>.buff_type` action kept as the second source. Rows that the
/// native `info_buff` table does not define stay blocked instead of reusing a
/// sibling row's id by assumption.
fn official_buff_type(
    catalog: &crate::arena::combat::CombatCatalog,
    weapon_type_id: u32,
) -> Option<u32> {
    let addbuff_type = official_addbuff_type(catalog, weapon_type_id);
    crate::combat_status::resolve_buff_type_id(weapon_type_id, addbuff_type)
}

/// Raw `addbuff_<skill>.buff_type` value, when the original action table has
/// one. Kept separate so `SkillEffectSpec` validates the same action row.
fn official_addbuff_type(
    catalog: &crate::arena::combat::CombatCatalog,
    weapon_type_id: u32,
) -> Option<u32> {
    catalog
        .actions
        .get(&format!("addbuff_{weapon_type_id}"))
        .and_then(|row| row.get("buff_type"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}


fn frames_contain_block(frames: &[Vec<u8>], message_id: u16, block_guid: u64) -> bool {
    frames.iter().any(|body| {
        let Some((id, offset)) = wire::decode_message_id(body) else {
            return false;
        };
        id == message_id
            && fields::read_u64(&body[offset..]).is_some_and(|(value, _)| value == block_guid)
    })
}

/// Game3023 names a world hit point but carries no bullet id. Reject reports
/// whose target block is outside the firing row's range or behind scene
/// geometry before any HP is written. The target block is a half-cell body, so
/// the final half-cell of the ray may enter its volume.
fn shield_hit_preflight(
    room: &crate::arena::ArenaRoom,
    origin: [f32; 3],
    target: u64,
    block_hash: u32,
    max_distance: Option<f32>,
) -> bool {
    let Some(center) = room.target_block_center(target, block_hash) else {
        return false;
    };
    if !origin.iter().chain(center.iter()).all(|value| value.is_finite()) {
        return false;
    }
    let delta: [f32; 3] = std::array::from_fn(|axis| center[axis] - origin[axis]);
    let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !distance.is_finite() {
        return false;
    }
    if let Some(max_distance) = max_distance
        && (!max_distance.is_finite()
            || max_distance <= 0.0
            || distance > max_distance + crate::arena::volley::BLOCK_SIZE)
    {
        return false;
    }
    if distance < 1e-4 {
        return true;
    }
    let direction = delta.map(|value| value / distance);
    let Some(geometry) = room.geometry.as_deref() else {
        return true;
    };
    match geometry.raycast(origin, direction, distance) {
        crate::arena_geometry::RaySample::Clear
        | crate::arena_geometry::RaySample::OutsideDomain => true,
        crate::arena_geometry::RaySample::Hit { distance: wall, .. } => {
            wall + crate::arena::volley::BLOCK_SIZE >= distance
        }
    }
}

/// Robots use the same target-side permissions as the server-owned guns.
/// Passing `now` explicitly keeps the 0.75 s damage reveal testable.
fn bot_targetable_at(
    room: &crate::arena::ArenaRoom,
    guid: u64,
    now: std::time::Instant,
) -> bool {
    !room.has_spec_perm_at(
        guid,
        crate::combat_status::COMBAT_SPEC_LOCK_FREE,
        now,
    ) && !room.has_spec_perm_at(
        guid,
        crate::combat_status::COMBAT_SPEC_INVISIBLE,
        now,
    )
}

/// Game3023 `emitter_type` is the shooter's native emitter action. Bind it to
/// the equipped weapon instead of accepting any action row name: the name is
/// `emit_<id>`, `raycast_emit_<id>` or `fake_raycast_emit_<id>` (optionally
/// with a recovered `_<n>` phase suffix), where `id` is the weapon type or the
/// reported block type for rows whose skill id differs from the block id.
/// Client-performed weapons name a `raycast_emit_*` row; rejecting that prefix
/// dropped every real shield report from those weapons.
fn shield_emitter_matches(name: &str, weapon_type: u32, block_type: u32) -> bool {
    let Some(rest) = name
        .strip_prefix("raycast_emit_")
        .or_else(|| name.strip_prefix("fake_raycast_emit_"))
        .or_else(|| name.strip_prefix("emit_"))
    else {
        return false;
    };
    let Some(id) = rest.split('_').next().and_then(|id| id.parse::<u32>().ok()) else {
        return false;
    };
    id == weapon_type || id == block_type
}

/// Encode the block-scoped native frames used by the light-box phase gate.
fn combat_block_frame(id: u16, block: u64) -> Vec<u8> {
    let mut output = wire::encode_message_id(id).expect("constant original message ID");
    output.extend(fields::encode_u64(block));
    output
}

/// Non-lethal state frame for one server-owned placed object. The native
/// builder cell reports mid-life HP through Game1624 and an ice-wall segment
/// through Game404; the projection is a tank and keeps its own block channel.
fn placed_state_frame(hit: &crate::arena_skills::PlacedHit) -> Option<Vec<u8>> {
    let hp = hit.after_hp.round().clamp(0.0, f32::from(u16::MAX)) as u32;
    match hit.item.kind {
        crate::arena_skills::PlacedKind::BuildBlock { .. } => {
            Some(crate::arena_messages::sync_build_block_hp(
                u64::from(hit.item.block_hash?),
                hp,
            ))
        }
        crate::arena_skills::PlacedKind::Summon { .. } => {
            Some(crate::arena_messages::icicle_state(hit.item.guid, hp))
        }
        crate::arena_skills::PlacedKind::Projection { .. } => None,
    }
}

/// Initial HP of one builder cell from `info_gameplay_builder.nxs` SCENE_CONF:
/// scenes 224 (700) and 226 carry 1000, the other 63 builder scenes 3000.
fn build_block_scene_hp(match_type: u16) -> f32 {
    match crate::arena_messages::private_match_scene(match_type) {
        Some(224 | 226) => 1000.0,
        _ => 3000.0,
    }
}

struct Reader<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, offset: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.input[self.offset..]
    }

    fn u8(&mut self) -> Result<u8, IdentityError> {
        let (value, used) = fields::read_u8(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn u32(&mut self) -> Result<u32, IdentityError> {
        let (value, used) = fields::read_u32(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn u64(&mut self) -> Result<u64, IdentityError> {
        let (value, used) = fields::read_u64(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn u16(&mut self) -> Result<u16, IdentityError> {
        let (value, used) = fields::read_u16(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn bytes(&mut self) -> Result<Vec<u8>, IdentityError> {
        let (value, used) = fields::read_bytes(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn f32(&mut self) -> Result<f32, IdentityError> {
        let (value, used) = fields::read_f32(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn string(&mut self) -> Result<Vec<u8>, IdentityError> {
        let (value, used) = fields::read_string(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }

    fn finish(&self) -> Result<(), IdentityError> {
        if self.offset == self.input.len() {
            Ok(())
        } else {
            Err(IdentityError::Protocol)
        }
    }

    fn count(&mut self) -> Result<usize, IdentityError> {
        let (value, used) =
            fields::decode_uleb32(self.remaining()).ok_or(IdentityError::Protocol)?;
        self.offset += used;
        Ok(value)
    }
}

/// The two Auth200 `auth_info` shapes. The pairing token is the loopback
/// account-free path; a QQ mailbox account is the only path off the host.
enum AuthInfo {
    Local(PlayerId, PlayerCredential),
    Account {
        register: bool,
        email: String,
        password: String,
        registration_invite: Option<String>,
    },
}

fn local_auth_info(input: &[u8]) -> Result<AuthInfo, IdentityError> {
    let value: serde_json::Value =
        serde_json::from_slice(input).map_err(|_| IdentityError::InvalidAuthInfo)?;
    let object = value.as_object().ok_or(IdentityError::InvalidAuthInfo)?;
    if object.contains_key("account_action") {
        return account_auth_info(object);
    }
    if object.len() != 2 {
        return Err(IdentityError::InvalidAuthInfo);
    }
    let id = object
        .get("local_player_id")
        .and_then(serde_json::Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or(IdentityError::InvalidAuthInfo)?;
    let hex = object
        .get("local_credential")
        .and_then(serde_json::Value::as_str)
        .ok_or(IdentityError::InvalidAuthInfo)?
        .as_bytes();
    if hex.len() != 64 {
        return Err(IdentityError::InvalidAuthInfo);
    }
    let mut bytes = [0u8; 32];
    for (target, pair) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
        let high = hex_nibble(pair[0]).ok_or(IdentityError::InvalidAuthInfo)?;
        let low = hex_nibble(pair[1]).ok_or(IdentityError::InvalidAuthInfo)?;
        *target = (high << 4) | low;
    }
    Ok(AuthInfo::Local(
        PlayerId::from_i64(id),
        PlayerCredential::from_bytes(bytes),
    ))
}

fn account_auth_info(
    object: &serde_json::Map<String, serde_json::Value>,
) -> Result<AuthInfo, IdentityError> {
    if object.len() != 3 && object.len() != 4 {
        return Err(IdentityError::InvalidAuthInfo);
    }
    let register = match object
        .get("account_action")
        .and_then(serde_json::Value::as_str)
    {
        Some("register") => true,
        Some("login") => false,
        _ => return Err(IdentityError::InvalidAuthInfo),
    };
    let email = object
        .get("account_email")
        .and_then(serde_json::Value::as_str)
        .ok_or(IdentityError::InvalidAuthInfo)?;
    let password = object
        .get("account_password")
        .and_then(serde_json::Value::as_str)
        .ok_or(IdentityError::InvalidAuthInfo)?;
    let registration_invite = match object.get("registration_invite_code") {
        Some(value) if register => Some(value.as_str().ok_or(IdentityError::InvalidAuthInfo)?.trim().to_owned())
            .filter(|value| !value.is_empty()),
        Some(_) => return Err(IdentityError::InvalidAuthInfo),
        None => None,
    };
    if object.len() == 4 && !object.contains_key("registration_invite_code") {
        return Err(IdentityError::InvalidAuthInfo);
    }
    Ok(AuthInfo::Account {
        register,
        email: email.to_owned(),
        password: password.to_owned(),
        registration_invite,
    })
}

fn auth_error(error: PlayerStoreError) -> IdentityError {
    match error {
        PlayerStoreError::InvalidCredential
        | PlayerStoreError::InvalidCredentials
        | PlayerStoreError::NotFound => IdentityError::InvalidCredential,
        PlayerStoreError::AccountExists => IdentityError::AccountExists,
        PlayerStoreError::RegistrationInviteRequired => IdentityError::RegistrationInviteRequired,
        PlayerStoreError::InvalidRegistrationInvite => IdentityError::InvalidRegistrationInvite,
        PlayerStoreError::PlayerDisabled => IdentityError::PlayerDisabled,
        PlayerStoreError::InvalidAccount | PlayerStoreError::InvalidAccountRequest => {
            IdentityError::InvalidAuthInfo
        }
        other => IdentityError::Store(other),
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn unix_millis() -> Result<u64, IdentityError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| IdentityError::Clock)?;
    Ok(elapsed.as_millis() as u64)
}

fn room_disconnect_grace_expired(until: Instant, now: Instant) -> bool {
    now >= until
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn response(message_id: u16, payload: Vec<u8>) -> Result<ClearFrame, IdentityError> {
    let mut body = wire::encode_message_id(message_id).map_err(|_| IdentityError::Protocol)?;
    body.extend(payload);
    Ok(ClearFrame { sequence: 0, body })
}

fn encoded_response(body: Vec<u8>) -> ClearFrame {
    ClearFrame { sequence: 0, body }
}

/// Game1333 `c_revive_position { revive_blue_points[], revive_red_points[],
/// team_revive_index }`.
fn encode_capture_revive_position(
    blue: &[[f32; 3]; 3],
    red: &[[f32; 3]; 3],
    team_revive_index: u8,
) -> Result<Vec<u8>, IdentityError> {
    let mut payload = Vec::new();
    payload.extend(fields::encode_uleb32(blue.len()));
    for position in blue {
        payload.extend(fields::encode_vector3(*position));
    }
    payload.extend(fields::encode_uleb32(red.len()));
    for position in red {
        payload.extend(fields::encode_vector3(*position));
    }
    payload.push(team_revive_index);
    Ok(response(1333, payload)?.body)
}

/// Game1340 `c_sync_revive_position { revive_points:revive_pos_data_by_team_id[] }`.
fn encode_capture_revive_sync(entries: &[(u32, [f32; 3]); 6]) -> Result<Vec<u8>, IdentityError> {
    let mut payload = fields::encode_uleb32(entries.len());
    for (team_id, position) in entries {
        payload.extend(fields::encode_u32(*team_id));
        payload.extend(fields::encode_vector3(*position));
    }
    Ok(response(1340, payload)?.body)
}

/// `c_auth_error` (206): `msg_id:uint32`, `args:string[]`.
fn auth_error_frame(reason: &str) -> Result<ClearFrame, IdentityError> {
    let mut body = fields::encode_u32(0);
    body.extend(fields::encode_uleb32(1));
    body.extend(fields::encode_string(reason.as_bytes()).map_err(|_| IdentityError::Protocol)?);
    response(206, body)
}

/// `c_verify_invite_code_result` (229): `succ:uint8`, `msg:string`.
fn invite_code_result_frame(success: bool, message: &str) -> Result<ClearFrame, IdentityError> {
    let mut body = fields::encode_u8(u8::from(success));
    body.extend(fields::encode_string(message.as_bytes()).map_err(|_| IdentityError::Protocol)?);
    response(229, body)
}

/// GUID space for scene objects the server itself places (ice wall segments,
/// builder blocks). Client entities use hashed 64-bit ids, so a dedicated high
/// range keeps server-created objects from colliding with them.
/// Rotates `vector` by the native `rotation` field, a `(x, y, z, w)` quaternion.
fn rotate_vector(rotation: [f32; 4], vector: [f32; 3]) -> [f32; 3] {
    let [x, y, z, w] = rotation;
    let norm = x * x + y * y + z * z + w * w;
    if !(norm.is_finite() && norm > 0.0) {
        return vector;
    }
    let scale = 2.0 / norm;
    let [vx, vy, vz] = vector;
    let tx = scale * (y * vz - z * vy);
    let ty = scale * (z * vx - x * vz);
    let tz = scale * (x * vy - y * vx);
    [
        vx + w * tx + (y * tz - z * ty),
        vy + w * ty + (z * tx - x * tz),
        vz + w * tz + (x * ty - y * tx),
    ]
}

/// World poses of `count` placed segments: the first at `pos`, every later one
/// advanced by the matching `model_offset` step rotated with `rot`.
fn placed_segment_positions(
    pos: [f32; 3],
    rot: [f32; 4],
    offsets: &[Vec<f32>],
    count: usize,
) -> Vec<[f32; 3]> {
    let mut positions = Vec::with_capacity(count);
    let mut cursor = pos;
    for index in 0..count {
        if index > 0
            && let Some(step) = offsets.get(index - 1)
            && step.len() >= 3
        {
            let delta = rotate_vector(rot, [step[0], step[1], step[2]]);
            cursor = [
                cursor[0] + delta[0],
                cursor[1] + delta[1],
                cursor[2] + delta[2],
            ];
        }
        positions.push(cursor);
    }
    positions
}

/// Game3053 body: `{ owner_id:uint64, pos:vector3, rot:rotation }`.
fn decode_placement_pose(payload: &[u8]) -> Option<(u64, [f32; 3], [f32; 4])> {
    let mut input = Reader::new(payload);
    let owner = input.u64().ok()?;
    let pos = [input.f32().ok()?, input.f32().ok()?, input.f32().ok()?];
    let rot = [
        input.f32().ok()?,
        input.f32().ok()?,
        input.f32().ok()?,
        input.f32().ok()?,
    ];
    input.finish().ok()?;
    Some((owner, pos, rot))
}

/// Game5000 body: `{ owner_id:uint64, block_type:uint8, coord:vector3,
/// rotation:rotation }`. `coord` is the builder grid cell, not a world point.
fn decode_build_block(payload: &[u8]) -> Option<(u64, u8, [f32; 3], [f32; 4])> {
    let mut input = Reader::new(payload);
    let owner = input.u64().ok()?;
    let block_type = input.u8().ok()?;
    let coord = [input.f32().ok()?, input.f32().ok()?, input.f32().ok()?];
    let rotation = [
        input.f32().ok()?,
        input.f32().ok()?,
        input.f32().ok()?,
        input.f32().ok()?,
    ];
    input.finish().ok()?;
    Some((owner, block_type, coord, rotation))
}

/// Game3049 body: `{ block_id:uint64, block_type:uint64, action_type:string,
/// hit_tank_id:uint64, hit_block_hash:uint64, hit_position:vector3,
/// hit_normal:vector3, is_shield:uint8 }`.
struct AutoGunHit {
    weapon_block_type: u32,
    hit_tank: u64,
    hit_block_hash: u64,
    is_shield: bool,
}

fn decode_auto_gun_hit(payload: &[u8]) -> Option<AutoGunHit> {
    let mut input = Reader::new(payload);
    let _block_guid = input.u64().ok()?;
    let weapon_block_type = u32::try_from(input.u64().ok()?).ok()?;
    let _action_type = input.string().ok()?;
    let hit_tank = input.u64().ok()?;
    let hit_block_hash = input.u64().ok()?;
    let _hit_position = [input.f32().ok()?, input.f32().ok()?, input.f32().ok()?];
    let _hit_normal = [input.f32().ok()?, input.f32().ok()?, input.f32().ok()?];
    let is_shield = input.u8().ok()?;
    input.finish().ok()?;
    Some(AutoGunHit {
        weapon_block_type,
        hit_tank,
        hit_block_hash,
        is_shield: is_shield != 0,
    })
}

/// Recovered `info_skill.max_distance` of 4020. The catalog carries the same
/// value on every auto-gun block row; keeping the 4020 row explicit lets a
/// malformed or older row still use the documented original range.
const AUTO_GUN_MAX_DISTANCE_4020: f32 = 35.0;
/// All recovered auto-gun rows carry `interval: -1.0`. The private server uses
/// this compatibility cadence until a positive same-family catalog value is
/// available; it is not claimed as an original fire interval.
const AUTO_GUN_COMPAT_INTERVAL: f32 = 0.25;
const AUTO_GUN_FAMILY: &[u32] = &[4020, 4021, 1004020, 1004021, 1061, 1062, 1065, 1066];

fn is_auto_gun_skill(config: &crate::arena::combat::SkillConfig) -> bool {
    matches!(
        config.skill_type.as_deref(),
        Some("skill_auto_gun" | "skill_big_auto_gun" | "skill_big_auto_gun_4_barrel")
    ) || matches!(
        config.weapon_component.as_deref(),
        Some("weapon_auto_shoot" | "weapon_big_auto_gun")
    )
}

fn auto_gun_interval(
    config: &crate::arena::combat::SkillConfig,
    catalog: &crate::arena::combat::CombatCatalog,
    garage: u32,
) -> f32 {
    config
        .fire_cadence()
        .or_else(|| {
            AUTO_GUN_FAMILY.iter().find_map(|block_type| {
                let block = crate::trial_messages::BlueprintBlock {
                    id: 0,
                    block_type: *block_type,
                    rotation: 0,
                    position: vec![0, 0, 0],
                };
                let weapon = catalog.weapon(
                    garage,
                    &block,
                    crate::arena::combat::EquipmentControl::Player,
                )?;
                is_auto_gun_skill(&weapon.config)
                    .then(|| weapon.config.fire_cadence())
                    .flatten()
            })
        })
        .filter(|interval| interval.is_finite() && *interval > 0.0)
        .unwrap_or(AUTO_GUN_COMPAT_INTERVAL)
}

/// Fire interval for a client-reported shot. `interval: -1.0` is a real value
/// in the catalog, so each candidate must be filtered before the next fallback
/// is tried; `Option::or_else` alone would stop at the negative row and leave
/// the cadence gate open.
fn reported_shot_interval(
    config: &crate::arena::combat::SkillConfig,
    catalog: &crate::arena::combat::CombatCatalog,
    garage: u32,
) -> Option<f32> {
    let positive = |seconds: f32| seconds.is_finite() && seconds > 0.0;
    config
        .interval
        .filter(|seconds| positive(*seconds))
        .or_else(|| config.release_cooldown().filter(|seconds| positive(*seconds)))
        .or_else(|| {
            is_auto_gun_skill(config).then(|| auto_gun_interval(config, catalog, garage))
        })
}

/// Recovered `info_skill.max_distance` shared by the 碧蓝使者 hand-gun rows.
/// The catalog carries 250 on every family row; the explicit value keeps that
/// documented original range when an older row omits the field.
const HAND_GUN_MAX_DISTANCE: f32 = 250.0;
/// The 2019 website lists 碧蓝使者 `ss` = 10 shots/s. Every hand-gun catalog
/// row carries `interval: -1.0`, so the server window uses the documented
/// 0.1 s cadence; a positive catalog `interval` takes precedence.
const HAND_GUN_COMPAT_INTERVAL: f32 = 0.1;
/// Corrected 2023 player measurement: 碧蓝使者 level 1/2 deal 100/110 to a
/// module. These are fallbacks for the two recovered block rows only; 4142
/// and 5004141 have no recovered HP profile and must not fall through to 40.
const HAND_GUN_DAMAGE_4140: u16 = 100;
const HAND_GUN_DAMAGE_4141: u16 = 110;

fn hand_gun_damage(block_type: u32) -> Option<u16> {
    match block_type {
        4140 => Some(HAND_GUN_DAMAGE_4140),
        4141 => Some(HAND_GUN_DAMAGE_4141),
        _ => None,
    }
}

fn is_hand_gun_skill(config: &crate::arena::combat::SkillConfig) -> bool {
    config.weapon_component.as_deref() == Some("weapon_hand_gun")
}

/// Catalog classification of a reported Game3020 block type. Resolving the
/// type through a stand-in block keeps forged reports identifiable even when
/// the attacker's blueprint does not carry that block.
fn is_hand_gun_report(
    catalog: &crate::arena::combat::CombatCatalog,
    garage: u32,
    block_type: u32,
) -> bool {
    let block = crate::trial_messages::BlueprintBlock {
        id: 0,
        block_type,
        rotation: 0,
        position: vec![0, 0, 0],
    };
    catalog
        .weapon(
            garage,
            &block,
            crate::arena::combat::EquipmentControl::Player,
        )
        .is_some_and(|weapon| is_hand_gun_skill(&weapon.config))
}

fn hand_gun_interval(config: &crate::arena::combat::SkillConfig) -> f32 {
    config
        .fire_cadence()
        .filter(|interval| interval.is_finite() && *interval > 0.0)
        .unwrap_or(HAND_GUN_COMPAT_INTERVAL)
}

fn parse_skill_extra(payload: &[u8]) -> Option<(u64, u64, SkillExtraParams)> {
    let mut input = Reader::new(payload);
    let tank_guid = input.u64().ok()?;
    let block_guid = input.u64().ok()?;
    let rest = payload.get(input.offset..)?;
    let (value, format) = fields::read_string(rest)
        .map(|(value, _)| value)
        .and_then(|value| decode_extra_value(&value))
        .or_else(|| {
            fields::read_bytes(rest)
                .map(|(value, _)| value)
                .and_then(|value| decode_extra_value(&value))
        })?;
    let object = value.as_object()?;
    let target_list = object
        .get("target_list")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(extra_u64).collect())
        .unwrap_or_default();
    let tank_speed = object.get("tank_speed").and_then(extra_f32);
    Some((
        tank_guid,
        block_guid,
        SkillExtraParams {
            target_list,
            button_aggregate: object.get("button_aggregate").cloned(),
            skill: object.get("skill").cloned(),
            tank_speed,
            source_format: Some(format),
        },
    ))
}

fn decode_extra_value(bytes: &[u8]) -> Option<(serde_json::Value, &'static str)> {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes)
        && value.is_object()
    {
        return Some((value, "json"));
    }
    let mut cursor = std::io::Cursor::new(bytes);
    let value = rmpv::decode::read_value(&mut cursor).ok()?;
    if cursor.position() as usize != bytes.len() {
        return None;
    }
    Some((rmpv_to_json(&value, 0)?, "msgpack"))
}

fn rmpv_to_json(value: &rmpv::Value, depth: u8) -> Option<serde_json::Value> {
    if depth > 32 {
        return None;
    }
    Some(match value {
        rmpv::Value::Nil => serde_json::Value::Null,
        rmpv::Value::Boolean(value) => serde_json::Value::Bool(*value),
        rmpv::Value::Integer(value) => value
            .as_u64()
            .map(serde_json::Value::from)
            .or_else(|| value.as_i64().map(serde_json::Value::from))?,
        rmpv::Value::F32(value) => number_json(f64::from(*value))?,
        rmpv::Value::F64(value) => number_json(*value)?,
        rmpv::Value::String(value) => serde_json::Value::String(value.as_str()?.to_owned()),
        rmpv::Value::Array(values) => serde_json::Value::Array(
            values
                .iter()
                .take(1024)
                .filter_map(|value| rmpv_to_json(value, depth + 1))
                .collect(),
        ),
        rmpv::Value::Map(entries) => {
            let mut object = serde_json::Map::new();
            for (key, value) in entries.iter().take(1024) {
                let Some(key) = key.as_str() else {
                    continue;
                };
                if let Some(value) = rmpv_to_json(value, depth + 1) {
                    object.insert(key.to_owned(), value);
                }
            }
            serde_json::Value::Object(object)
        }
        rmpv::Value::Binary(_) | rmpv::Value::Ext(_, _) => return None,
    })
}

fn number_json(value: f64) -> Option<serde_json::Value> {
    serde_json::Number::from_f64(value).map(serde_json::Value::Number)
}

fn extra_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
}

fn extra_f32(value: &serde_json::Value) -> Option<f32> {
    let value = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|value| value.parse().ok()))? as f32;
    value.is_finite().then_some(value)
}

fn command_guid(value: &serde_json::Value) -> Option<u64> {
    extra_u64(value)
        .or_else(|| value.get("player_id").and_then(extra_u64))
        .or_else(|| value.get("guid").and_then(extra_u64))
        .or_else(|| value.get("target_guid").and_then(extra_u64))
        .or_else(|| value.get("target").and_then(extra_u64))
}

fn live_command_room_kind(value: &serde_json::Value) -> Result<Option<String>, String> {
    let Some(raw) = value
        .get("kind")
        .or_else(|| value.get("namespace"))
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    let kind = raw.trim().to_ascii_lowercase();
    if kind.is_empty() {
        return Ok(None);
    }
    let kind = kind.split(':').next().unwrap_or(&kind);
    match kind {
        "match" | "arena" | "match_room" => Ok(Some("match".to_owned())),
        "lobby" | "hall" | "lobby_room" => Ok(Some("lobby".to_owned())),
        _ => Err("kind must be match or lobby".to_owned()),
    }
}

/// One validated `s_gm_order` request. All fields come from the wire; the
/// actor's level is resolved separately from the real administrator binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GmAction {
    Mute,
    Ban,
    Kick,
    Spectate,
}

impl GmAction {
    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "mute" => Some(Self::Mute),
            "ban" => Some(Self::Ban),
            "kick" => Some(Self::Kick),
            "spectate" => Some(Self::Spectate),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Mute => "mute",
            Self::Ban => "ban",
            Self::Kick => "kick",
            Self::Spectate => "spectate",
        }
    }

    /// Moderator handles mute/kick/spectate; an account ban needs an admin.
    const fn required_level(self) -> u8 {
        match self {
            Self::Mute | Self::Kick | Self::Spectate => 1,
            Self::Ban => 2,
        }
    }

    const fn accepts_duration(self) -> bool {
        matches!(self, Self::Mute | Self::Ban)
    }

    const fn default_duration(self) -> u32 {
        match self {
            Self::Mute => 600,
            Self::Ban => 86_400,
            Self::Kick | Self::Spectate => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GmOrder {
    action: GmAction,
    target: u64,
    duration: Option<u32>,
    scope: Option<String>,
}

impl IdentityCore {
    #[cfg(feature = "embedded-arena-geometry")]
    pub fn new(
        store: PlayerStore,
        config: IdentityConfig,
        world: crate::world::World,
        catalog: crate::catalog::Catalog,
    ) -> Self {
        let geometry = crate::arena_bot_runtime::recovered_arena_geometry()
            .expect("embedded arena geometry is valid");
        Self::new_with_arena_geometry(store, config, world, catalog, std::sync::Arc::new(geometry))
    }

    pub(crate) fn new_with_arena_geometry(
        store: PlayerStore,
        config: IdentityConfig,
        world: crate::world::World,
        catalog: crate::catalog::Catalog,
        arena_geometry: std::sync::Arc<crate::arena_geometry::ArenaGeometry>,
    ) -> Self {
        let live = LiveState::detect();
        let penalties = std::sync::Arc::new(PenaltyGate::new(store.path()));
        if let Ok(connection) = rusqlite::Connection::open(store.path()) {
            let _ = crate::admin_auth::ensure_binding_schema(&connection);
        }
        let arena_chat = ArenaChat::new()
            .with_mutes(live.mutes())
            .with_penalties(std::sync::Arc::clone(&penalties));
        Self {
            store,
            config,
            world,
            catalog,
            shop_gifts: ShopGiftCatalog::default(),
            rooms: crate::arena::RoomRegistry::new(),
            match_teams: identity_match_team::MatchTeams::default(),
            private_actions: identity_private_actions::PrivateActions::default(),
            private_kicks: Vec::new(),
            infinite_bot_wait: BTreeMap::new(),
            mode_matches: BTreeMap::new(),
            skill_placements: BTreeMap::new(),
            projection_schedule: identity_projection_combat::ProjectionSchedule::default(),
            combat_buffs: BTreeMap::new(),
            teleport_flights: BTreeMap::new(),
            aoi_missiles: BTreeMap::new(),
            auto_gun_last_hit: BTreeMap::new(),
            shield_hit_last: BTreeMap::new(),
            auto_gun_notes: BTreeSet::new(),
            pending_physics: BTreeMap::new(),
            tickets: BTreeMap::new(),
            game_sessions: BTreeMap::new(),
            native_physics_qa: None,
            bot_blueprint_account: 1,
            bot_blueprint_garage_mode: crate::arena::STARTER_GARAGE_MODE,
            #[cfg(test)]
            bot_template_override: None,
            arena_bot_count: 0,
            bot_preferred_distance: 160.0,
            bot_distance_tolerance: 40.0,
            arena_geometry,
            scene_ground: crate::scene_ground::SceneGroundIndex::empty(),
            social: None,
            moments: None,
            remote_bombs: identity_remote_bomb::RemoteBombSchedule::default(),
            bombardments: identity_bombardment::BombardmentSchedule::default(),
            arena_chat,
            penalties,
            voice: VoiceHub::new(),
            lobby: None,
            capture_spectators: crate::capture_spectator::SpectatorRegistry::default(),
            spectator_settled: BTreeSet::new(),
            parties: PartyStore::new(),
            live,
            skill_extras: BTreeMap::new(),
            client: None,
            activity_settled: BTreeSet::new(),
            shield_pool_tick: None,
            weapon_cd_gate: BTreeMap::new(),
            ult_ready_gate: BTreeMap::new(),
            entry_state_pending: BTreeSet::new(),
        }
    }

    pub fn with_lobby(mut self, lobby: crate::lobby_rooms::LobbyStore) -> Self {
        self.lobby = Some(lobby);
        self
    }

    pub(crate) fn embedded_admin_players(&mut self) -> &mut PlayerStore {
        &mut self.store
    }

    pub(crate) fn embedded_admin_lobby(&mut self) -> Option<&mut crate::lobby_rooms::LobbyStore> {
        self.lobby.as_mut()
    }

    pub(crate) fn ensure_configured_social_lobby(&mut self) -> Result<(), IdentityError> {
        let room = self
            .lobby
            .as_ref()
            .ok_or(IdentityError::WrongPhase)?
            .configured_room(crate::lobby_rooms::LOBBY_ROOM_ID)
            .map_err(IdentityError::Store)?
            .ok_or(IdentityError::Protocol)?;
        self.rooms
            .ensure_social_lobby(&room)
            .map_err(|_| IdentityError::Protocol)?;
        Ok(())
    }

    pub fn with_shop_gifts(mut self, shop_gifts: ShopGiftCatalog) -> Self {
        self.shop_gifts = shop_gifts;
        self
    }

    /// Connect the admin-backed client data stored in the same SQLite file.
    /// A failure is reported once and leaves the static protocol paths intact.
    pub fn with_client_db(mut self, path: &std::path::Path) -> Self {
        match crate::client_notice::ClientData::open(path) {
            Ok(client) => self.client = Some(client),
            Err(error) => eprintln!("client data unavailable: {error}"),
        }
        self
    }

    /// Group chat has no native client protocol. Recorded here so the admin
    /// backend and the runtime report the same blocked state.
    pub fn group_chat_status(&self) -> &'static str {
        crate::client_notice::GROUP_CHAT_STATUS
    }

    /// Outbox consumption point for a future client-side group-chat patch.
    pub fn group_chat_outbox_pending(&self, dir: &std::path::Path) -> Vec<serde_json::Value> {
        crate::client_notice::group_outbox_pending(dir)
    }

    pub fn with_social(mut self, social: SocialHub) -> Self {
        let mutes = self.live.mutes();
        let mut social = social;
        social.set_mutes(mutes);
        social.set_penalties(std::sync::Arc::clone(&self.penalties));
        self.social = Some(social);
        self
    }

                                                                                                                                                   pub fn with_live_dir(self, dir: impl Into<std::path::PathBuf>) -> Self {
        if let Some(live) = LiveState::at(dir) {
            self.with_live_state(live)
        } else {
            self
        }
    }

    pub(crate) fn with_live_state(mut self, live: LiveState) -> Self {
        self.live = live;
        let mutes = self.live.mutes();
        self.arena_chat = std::mem::take(&mut self.arena_chat).with_mutes(mutes.clone());
        if let Some(social) = self.social.as_mut() {
            social.set_mutes(mutes);
        }
        self.arena_chat = std::mem::take(&mut self.arena_chat)
            .with_penalties(std::sync::Arc::clone(&self.penalties));
        if let Some(social) = self.social.as_mut() {
            social.set_penalties(std::sync::Arc::clone(&self.penalties));
        }
        self
    }

    pub fn with_arena_bots(mut self, account: u32, garage_mode: u32, count: usize) -> Self {
        self.bot_blueprint_account = account;
        self.bot_blueprint_garage_mode = garage_mode;
        self.arena_bot_count = count.min(5);
        self
    }

    pub fn with_bot_distance(mut self, preferred: f32, tolerance: f32) -> Self {
        self.bot_preferred_distance = preferred;
        self.bot_distance_tolerance = tolerance;
        self
    }

    /// Robot ground samples for scenes other than the embedded arena fixture.
    pub fn with_scene_ground(mut self, ground: crate::scene_ground::SceneGroundIndex) -> Self {
        self.scene_ground = ground;
        self
    }

    /// Full exported scene triangles for robot ground, walls and line of
    /// sight. This is an experimental private-server collision policy, not a
    /// recovered native collider set. Scenes without a bundle keep the
    /// configured arena fallback and the scene ground profile.
    pub fn with_scene_triangles(
        mut self,
        cache: crate::scene_triangles::SceneGeometryCache,
    ) -> Self {
        self.rooms.set_scene_geometry(cache);
        self
    }

    fn enabled(&self, id: PlayerId) -> Result<(), IdentityError> {
        match self.store.load(id) {
            Ok(player) if player.enabled => Ok(()),
            Ok(_) => Err(IdentityError::PlayerDisabled),
            Err(PlayerStoreError::NotFound) => Err(IdentityError::InvalidTicket),
            Err(error) => Err(IdentityError::Store(error)),
        }
    }

    /// Account/IP/device ban check. The reason stays in the server log; the
    /// client only sees the existing disabled-player failure.
    fn reject_banned(&self, player: PlayerId, ip: Option<IpAddr>) -> Result<(), IdentityError> {
        let now = penalty_gate::now_seconds();
        match self.penalties.active_ban(player.get(), ip, None, now) {
            Some(ban) => {
                eprintln!(
                    "penalty rejected: player={} scope={} expires_at={:?} reason={:?}",
                    player.get(),
                    ban.scope.as_str(),
                    ban.expires_at,
                    ban.reason
                );
                Err(IdentityError::PlayerDisabled)
            }
            None => Ok(()),
        }
    }

    fn revalidate_enabled(&self, game: &mut GameSession) -> Result<(), IdentityError> {
        let now = Instant::now();
        if now.saturating_duration_since(game.enabled_checked_at) >= PLAYER_ENABLED_RECHECK_INTERVAL
        {
            self.enabled(game.player)?;
            if let Some(ban) = self.penalties.active_ban(
                game.player.get(),
                game.client_ip,
                None,
                penalty_gate::now_seconds(),
            ) {
                eprintln!(
                    "penalty revoked session: player={} scope={} expires_at={:?}",
                    game.player.get(),
                    ban.scope.as_str(),
                    ban.expires_at
                );
                return Err(IdentityError::PlayerDisabled);
            }
            game.enabled_checked_at = now;
        }
        Ok(())
    }

    /// `c_player_data` (1502) body for one player's own client. The level is
    /// read from the real administrator binding on every sync; an unbound
    /// account is reported as 0 so a stale client menu disappears.
    fn admin_level_body(&mut self, player: PlayerId) -> Result<Option<Vec<u8>>, IdentityError> {
        let level = match crate::admin_auth::player_admin_state(self.store.path(), player.get()) {
            crate::admin_auth::PlayerAdminState::Bound(level) => level,
            crate::admin_auth::PlayerAdminState::Revoked => {
                // An unbind leaves one persisted notice: the current session
                // receives level 0 exactly once, then 1502 stops entirely.
                if !crate::admin_auth::take_revocation(self.store.path(), player.get()) {
                    return Ok(None);
                }
                0
            }
            crate::admin_auth::PlayerAdminState::None => return Ok(None),
        };
        let entity = match self.store.load(player) {
            Ok(entity) => entity,
            Err(PlayerStoreError::NotFound) => return Ok(None),
            Err(error) => return Err(IdentityError::Store(error)),
        };
        let mut record = serde_json::Map::new();
        record.insert("name".to_owned(), serde_json::Value::String(entity.name));
        record.insert("admin_level".to_owned(), serde_json::Value::from(level));
        let mut root = serde_json::Map::new();
        root.insert(
            (player.get() as u64).to_string(),
            serde_json::Value::Object(record),
        );
        let text = serde_json::to_string(&serde_json::Value::Object(root))
            .map_err(|_| IdentityError::Protocol)?;
        let mut body = wire::encode_message_id(1502).map_err(|_| IdentityError::Protocol)?;
        body.extend(fields::encode_string(text.as_bytes()).map_err(|_| IdentityError::Protocol)?);
        Ok(Some(body))
    }

    /// `c_combat_string` (583) carries the real GM result text to the
    /// operator. It has no result code, so the text is built only after the
    /// action actually succeeded or failed.
    fn combat_string_frame(text: &str) -> Result<ClearFrame, IdentityError> {
        let mut body = wire::encode_message_id(583).map_err(|_| IdentityError::Protocol)?;
        body.extend(fields::encode_string(text.as_bytes()).map_err(|_| IdentityError::Protocol)?);
        Ok(encoded_response(body))
    }

    /// Game1000 `s_gm_order{order:string}`. JSON is the client patch's
    /// grammar; the original debug-wizard `action target [duration] [scope]`
    /// text is accepted as a compatible fallback.
    fn parse_gm_order(payload: &[u8]) -> Result<GmOrder, String> {
        let (raw, used) = fields::read_string(payload).ok_or("命令文本缺失")?;
        if used != payload.len() {
            return Err("命令字段格式错误".to_owned());
        }
        let text = String::from_utf8(raw).map_err(|_| "命令不是 UTF-8".to_owned())?;
        let mut text = text.trim();
        if let Some(rest) = text.strip_prefix("$$").or_else(|| text.strip_prefix('!')) {
            text = rest.trim();
        }
        if text.is_empty() {
            return Err("命令为空".to_owned());
        }
        let mut order = if text.starts_with('{') {
            let value: serde_json::Value =
                serde_json::from_str(text).map_err(|_| "JSON 解析失败".to_owned())?;
            let object = value.as_object().ok_or("JSON 必须是对象")?;
            if object.get("v").and_then(extra_u64).unwrap_or(1) != 1 {
                return Err("不支持的命令版本".to_owned());
            }
            let action = object
                .get("action")
                .and_then(serde_json::Value::as_str)
                .ok_or("缺少 action")?;
            let target = object
                .get("target")
                .and_then(extra_u64)
                .ok_or("缺少 target")?;
            let duration = object
                .get("duration")
                .and_then(extra_u64)
                .map(|value| u32::try_from(value).map_err(|_| "时长超出范围".to_owned()))
                .transpose()?;
            let scope = object
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            GmOrder {
                action: GmAction::parse(action).ok_or("未知操作")?,
                target,
                duration,
                scope,
            }
        } else {
            let mut parts = text.split_whitespace();
            let action = parts.next().ok_or("缺少操作")?;
            let target: u64 = parts
                .next()
                .ok_or("缺少目标")?
                .parse()
                .map_err(|_| "目标 GUID 无效".to_owned())?;
            let duration = parts
                .next()
                .map(|value| value.parse::<u32>().map_err(|_| "时长无效".to_owned()))
                .transpose()?;
            let scope = parts.next().map(str::to_owned);
            if parts.next().is_some() {
                return Err("命令参数过多".to_owned());
            }
            GmOrder {
                action: GmAction::parse(action).ok_or("未知操作")?,
                target,
                duration,
                scope,
            }
        };
        if order.target == 0 || order.target > i64::MAX as u64 {
            return Err("目标 GUID 无效".to_owned());
        }
        if order.action.accepts_duration() {
            if order.duration.is_none() {
                order.duration = Some(order.action.default_duration());
            }
        } else if order.duration.is_some() {
            return Err("该操作不接受时长".to_owned());
        }
        Ok(order)
    }

    fn game_gm_order(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let operator = game.player;
        let mut extra_frames: Vec<Vec<u8>> = Vec::new();
        let (success, text, detail) = match Self::parse_gm_order(payload) {
            Ok(order) => {
                let base = serde_json::json!({
                    "action": order.action.as_str(),
                    "target": order.target.to_string(),
                    "duration": order.duration,
                    "scope": order.scope,
                });
                match self.apply_gm_order(operator, game.ticket, &order) {
                    Ok((message, frames)) => {
                        extra_frames = frames;
                        (true, message, base)
                    }
                    Err(error) => {
                        let mut detail = base;
                        detail["error"] = serde_json::Value::String(error.clone());
                        (false, format!("操作失败：{error}"), detail)
                    }
                }
            }
            Err(error) => (
                false,
                format!("操作失败：{error}"),
                serde_json::json!({ "error": error }),
            ),
        };
        let now = now_seconds() as i64;
        let binding = crate::admin_auth::binding_for_player_at(self.store.path(), operator.get());
        if let Ok(connection) = rusqlite::Connection::open(self.store.path()) {
            let _ = crate::admin_store::ensure_schema(&connection);
            let (actor, role) = match binding.as_ref() {
                Some(binding) => (binding.username.as_str(), binding.role.as_str()),
                None => ("player", "none"),
            };
            let _ = crate::admin_store::audit(
                &connection,
                actor,
                role,
                "gm.order",
                &format!("player:{}", operator.get()),
                &serde_json::json!({ "ok": success, "detail": detail }),
                now,
            );
        }
        let mut output: Vec<ClearFrame> = extra_frames.into_iter().map(encoded_response).collect();
        output.push(Self::combat_string_frame(&text)?);
        Ok(output)
    }

    fn apply_gm_order(
        &mut self,
        operator: PlayerId,
        operator_ticket: [u8; 32],
        order: &GmOrder,
    ) -> Result<(String, Vec<Vec<u8>>), String> {
        let binding = crate::admin_auth::binding_for_player_at(self.store.path(), operator.get())
            .ok_or("当前账号未绑定管理员")?;
        let actor_level = binding.admin_level();
        if actor_level < order.action.required_level() {
            return Err("当前管理员等级不足".to_owned());
        }
        if order.target == operator.get() as u64 {
            return Err("不能对自己操作".to_owned());
        }
        let target = PlayerId::from_i64(order.target as i64);
        self.store.load(target).map_err(|error| match error {
            PlayerStoreError::NotFound => "目标不存在".to_owned(),
            _ => "目标读取失败".to_owned(),
        })?;
        let target_level = crate::admin_auth::player_admin_level(self.store.path(), target.get());
        if target_level >= actor_level {
            return Err("目标权限不低于操作者".to_owned());
        }
        let ticket = self
            .session_ticket_for_guid(order.target)
            .ok_or("目标已离线")?;
        let now = now_seconds() as i64;
        match order.action {
            GmAction::Mute => {
                let duration = order.duration.unwrap_or(600);
                if !(1..=31_536_000).contains(&duration) {
                    return Err("禁言时长无效".to_owned());
                }
                let scopes: Vec<&'static str> = match order.scope.as_deref().unwrap_or("all") {
                    "all" => vec!["global", "game", "friend"],
                    "global" => vec!["global"],
                    "game" => vec!["game"],
                    "friend" => vec!["friend"],
                    _ => return Err("禁言范围无效".to_owned()),
                };
                let connection = rusqlite::Connection::open(self.store.path())
                    .map_err(|_| "惩罚数据库不可用".to_owned())?;
                crate::admin_store::ensure_schema(&connection)
                    .map_err(|_| "惩罚表不可用".to_owned())?;
                let transaction = connection
                    .unchecked_transaction()
                    .map_err(|_| "惩罚写入失败".to_owned())?;
                let expires_at = now.saturating_add(i64::from(duration));
                for scope in &scopes {
                    crate::admin_store::create_penalty(
                        &transaction,
                        Some(target.get()),
                        "mute",
                        scope,
                        None,
                        "gm_order",
                        &binding.username,
                        now,
                        Some(expires_at),
                    )
                    .map_err(|_| "禁言写入失败".to_owned())?;
                }
                transaction
                    .commit()
                    .map_err(|_| "禁言提交失败".to_owned())?;
                self.penalties.invalidate();
                self.deliver(ticket, vec![penalty_gate::gm_sync_frame(now, duration)])
                    .map_err(|_| "禁言已记录但通知失败".to_owned())?;
                Ok((
                    format!("禁言成功：玩家 {}，{} 秒", order.target, duration),
                    Vec::new(),
                ))
            }
            GmAction::Ban => {
                let duration = order.duration.unwrap_or(86_400);
                if !(1..=315_360_000).contains(&duration) {
                    return Err("封号时长无效".to_owned());
                }
                let scope = order.scope.as_deref().unwrap_or("account");
                let target_value = match scope {
                    "account" => order.target.to_string(),
                    "ip" => self
                        .game_sessions
                        .get(&ticket)
                        .and_then(Option::as_ref)
                        .and_then(|session| session.client_ip)
                        .map(|ip| ip.to_string())
                        .ok_or("目标 IP 未知")?,
                    "device" => return Err("设备标识不可用".to_owned()),
                    _ => return Err("封号范围无效".to_owned()),
                };
                let connection = rusqlite::Connection::open(self.store.path())
                    .map_err(|_| "惩罚数据库不可用".to_owned())?;
                crate::admin_store::ensure_schema(&connection)
                    .map_err(|_| "惩罚表不可用".to_owned())?;
                crate::admin_store::create_penalty(
                    &connection,
                    Some(target.get()),
                    "ban",
                    scope,
                    Some(&target_value),
                    "gm_order",
                    &binding.username,
                    now,
                    Some(now.saturating_add(i64::from(duration))),
                )
                .map_err(|_| "封号写入失败".to_owned())?;
                self.penalties.invalidate();
                self.retire_player_game_sessions(target)
                    .map_err(|_| "封号已记录但会话下线失败".to_owned())?;
                Ok((
                    format!("封号成功：玩家 {} 已被踢下线", order.target),
                    Vec::new(),
                ))
            }
            GmAction::Kick => {
                if let Some(room_id) = self.find_room_for_guid(order.target) {
                    self.kick_member(room_id, order.target)?;
                    return Ok((
                        format!("踢出成功：玩家 {} 已离开竞技房间", order.target),
                        Vec::new(),
                    ));
                }
                let lobby_room = self.lobby.as_ref().and_then(|lobby| {
                    lobby
                        .member_room(target)
                        .ok()
                        .flatten()
                        .or_else(|| lobby.watcher_room(target).ok().flatten())
                });
                let Some(room_id) = lobby_room else {
                    return Err("目标不在房间".to_owned());
                };
                if let Some(lobby) = self.lobby.as_ref() {
                    let _ = lobby.leave_watcher(target);
                    let _ = lobby.leave_room(target);
                }
                self.deliver(ticket, vec![crate::capture_spectator::encode_room_left()])
                    .map_err(|_| "踢出已执行但通知失败".to_owned())?;
                self.broadcast_room_state(
                    room_id,
                    crate::capture_spectator::ROOM_SYNC_ON_BACK_TO_LOBBY,
                    None,
                )
                .map_err(|_| "踢出已执行但房间同步失败".to_owned())?;
                Ok((
                    format!("踢出成功：玩家 {} 已离开房间", order.target),
                    Vec::new(),
                ))
            }
            GmAction::Spectate => {
                let room_id = self
                    .find_room_for_guid(order.target)
                    .ok_or("目标不在竞技房间")?;
                let (_, frames) = self.force_spectate_frames(
                    operator.get() as u64,
                    Some(order.target),
                    room_id,
                    operator_ticket,
                )?;
                Ok((format!("观战成功：正在观战玩家 {}", order.target), frames))
            }
        }
    }

    /// Transport loss preserves room membership and the saved replay window.
    /// A replaced reader can close only the outbox it originally owned.
    pub fn disconnect_connection(
        &mut self,
        connection: &ConnectionState,
    ) -> Result<(), IdentityError> {
        let mut current_binding = false;
        let mut play_credit = None;
        let mut disconnected_at = None;
        if let Some(binding) = connection.game_binding
            && let Some(game) = self
                .game_sessions
                .get_mut(&binding.ticket)
                .and_then(Option::as_mut)
            && game
                .outbox
                .as_ref()
                .is_some_and(|outbox| std::sync::Arc::ptr_eq(outbox, &connection.outbox))
            && let Some(outbox) = game.outbox.take()
        {
            current_binding = true;
            outbox.close();
            // The transport may never come back, so the last segment is
            // flushed here even when it is shorter than the tick throttle.
            play_credit = Self::take_play_credit(game, 1);
            let now = Instant::now();
            game.disconnected_at = Some(now);
            disconnected_at = Some(now);
        }
        self.credit_play_time(play_credit)?;
        connection.outbox.close();
        if !current_binding {
            return Ok(());
        }
        let ticket = connection.game_binding.unwrap().ticket;
        let (player, arena) = self
            .game_sessions
            .get(&ticket)
            .and_then(Option::as_ref)
            .map(|game| (game.player, game.arena))
            .ok_or(IdentityError::InvalidTicket)?;
        let guid = player.get() as u64;
        let team_cleanup = self.game_team_disconnect(guid);
        if let Some(room) = arena {
            self.private_member_departed(room, guid)?;
            self.flush_private_kicks()?;
        }
        let lobby_room = if let Some(lobby) = self.lobby.as_ref() {
            let member = lobby.member_room(player).map_err(IdentityError::Store)?;
            let watcher = lobby.watcher_room(player).map_err(IdentityError::Store)?;
            member.or(watcher)
        } else {
            None
        };
        let retained_room = (arena.is_some() || lobby_room.is_some()).then(|| RetainedRoom {
            room_id: arena
                .and_then(|room_id| self.rooms.get(room_id))
                .and_then(crate::arena::ArenaRoom::lobby_room_id)
                .or(lobby_room),
            until: disconnected_at.expect("current binding recorded its close time")
                + ROOM_DISCONNECT_GRACE,
        });
        self.game_sessions
            .get_mut(&ticket)
            .and_then(Option::as_mut)
            .ok_or(IdentityError::InvalidTicket)?
            .retained_room = retained_room;
        if arena.is_some() || lobby_room.is_some() {
            // Keep room membership and its services alive for the grace
            // window. A later Game12 rebinds this exact session and seat.
            if let Some(lobby) = self.lobby.as_ref() {
                lobby.mark_offline(player).map_err(IdentityError::Store)?;
            }
        } else {
            self.capture_spectators.remove(&ticket);
            if let Some(lobby) = self.lobby.as_ref() {
                lobby.leave_room(player).map_err(IdentityError::Store)?;
                lobby.mark_offline(player).map_err(IdentityError::Store)?;
            }
        }
        if let Some(social) = self.social.as_mut() {
            let outbound = social.detach(guid).map_err(IdentityError::Social)?;
            self.relay_outbound(guid, outbound)?;
        }
        team_cleanup
    }

    /// Game702 `c_sync_season_data` + Game705 `c_season_start` for the season
    /// the admin panel selected into `world.json`. Both bodies follow the
                                                                             /// (702: grade/points/ratio/speedups/season/exhibit/pay/free-end;
    /// 705: season_id only). The server has no per-account season progress, so
    /// the account fields stay at the client's own zero defaults.
    fn season_sync_frames(&self) -> Vec<Vec<u8>> {
        let season_id = self.world.season_id();
        if !(1..=25).contains(&season_id) {
            return Vec::new();
        }
        let mut sync = crate::wire::encode_message_id(702).expect("constant original message ID");
        sync.extend(crate::fields::encode_u32(0)); // season_grade
        sync.extend(crate::fields::encode_u32(0)); // season_points
        sync.extend(crate::fields::encode_f32(1.0)); // season_points_ratio
        sync.extend(crate::fields::encode_u64(0)); // season_points_speedups
        sync.extend(crate::fields::encode_u32(season_id));
        sync.extend(crate::fields::encode_u32(0)); // season_exhibit
        sync.extend(crate::fields::encode_u32(0)); // season_pay_acc
        sync.extend(crate::fields::encode_u32(0)); // season_free_acc_end_time
        let mut start = crate::wire::encode_message_id(705).expect("constant original message ID");
        start.extend(crate::fields::encode_u32(season_id));
        vec![sync, start]
    }

    fn deliver(&mut self, ticket: [u8; 32], messages: Vec<Vec<u8>>) -> Result<(), IdentityError> {
        let game = self
            .game_sessions
            .get_mut(&ticket)
            .and_then(Option::as_mut)
            .ok_or(IdentityError::WrongPhase)?;
        let mut output: Vec<_> = messages.into_iter().map(encoded_response).collect();
        Self::save_game_output(game, &mut output, self.native_physics_qa)?;
        if let Some(outbox) = &game.outbox {
            if let Some(qa) = self.native_physics_qa {
                qa.observe_outbound(game.player, &output);
            }
            outbox.extend(output);
        }
        Ok(())
    }

    fn social_profile(&self, player: PlayerId) -> Result<SocialProfile, IdentityError> {
        let entity = self.store.load(player).map_err(IdentityError::Store)?;
        Ok(SocialProfile::new(
            entity.id.get() as u64,
            entity.name,
            0,
            0,
            0,
        ))
    }

    fn relay_outbound(
        &mut self,
        local_guid: u64,
        outbound: Vec<Outbound>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut local = Vec::new();
        let mut deliveries: BTreeMap<[u8; 32], Vec<Vec<u8>>> = BTreeMap::new();
        for message in outbound {
            if message.to == local_guid {
                local.push(encoded_response(message.body));
                continue;
            }
            let Some(ticket) = self
                .game_sessions
                .iter()
                .find(|(_, session)| {
                    session.as_ref().is_some_and(|session| {
                        session.player.get() as u64 == message.to && session.outbox.is_some()
                    })
                })
                .map(|(ticket, _)| *ticket)
            else {
                continue;
            };
            deliveries.entry(ticket).or_default().push(message.body);
        }
        for (ticket, messages) in deliveries {
            self.deliver(ticket, messages)?;
        }
        Ok(local)
    }

    fn attach_social(&mut self, player: PlayerId) -> Result<Vec<ClearFrame>, IdentityError> {
        let profile = self.social_profile(player)?;
        let Some(social) = self.social.as_mut() else {
            return Ok(Vec::new());
        };
        let outbound = social
            .attach(profile, unix_millis()?)
            .map_err(IdentityError::Social)?;
        self.relay_outbound(player.get() as u64, outbound)
    }

    fn join_arena_chat(
        &mut self,
        ticket: [u8; 32],
        player: PlayerId,
        room_id: crate::arena::RoomId,
    ) -> Result<(), IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let member = room.members.get(&ticket).ok_or(IdentityError::WrongPhase)?;
        if !member.entered {
            return Ok(());
        }
        self.arena_chat.join(
            room_id,
            ArenaMember::new(player.get() as u64, member.player.name.clone(), 0, 0, 0),
        );
        Ok(())
    }

    fn leave_arena_services(
        &mut self,
        guid: u64,
        room_id: crate::arena::RoomId,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        self.private_member_departed(room_id, guid)?;
        self.remove_gravity_guns_for_player(room_id, guid)?;
        self.remove_magnets_for_player(room_id, guid)?;
        self.clear_room_balloon_owner(room_id, guid)?;
        let tether = self.take_departing_tethers(room_id, guid);
        let mut cleanup = self.take_skill_frames(room_id, Some(guid), false);
        cleanup.extend(self.take_member_phantom_frames(room_id, guid));
        let mut copy_gravity = Vec::new();
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.aero_toggles.remove_owner(guid);
            cleanup.extend(identity_detector_dispatch::clear_detector_owner(room, guid)
                .into_iter().filter(|frame| frame.to.is_none()).map(|frame| frame.body));
            cleanup.extend(self.remote_bombs.remove_owner(room_id, room.scene_id(), guid).frames);
            if let Some(ticket) = room.members.iter().find_map(|(ticket, member)| {
                (member.player.id.get() as u64 == guid).then_some(*ticket)
            }) {
                let mut copies = std::mem::take(&mut room.copy_tanks);
                let frames = copies.restore(
                    room, &self.config.combat, ticket,
                    identity_copy_tank::CopyEnd::Leave, Instant::now(),
                );
                copy_gravity = copies.take_gravity_outputs();
                copies.remove_owner(ticket);
                room.copy_tanks = copies;
                match frames {
                    Ok(frames) => cleanup.extend(frames.into_iter().map(|frame| frame.body)),
                    Err(error) => eprintln!("vehicle copy departure in room {room_id} failed: {error:?}"),
                }
            }
        }
        for output in copy_gravity {
            self.deliver_gravity_output(room_id, None, Some(guid), Instant::now(), output)?;
        }
        cleanup.extend(tether.broadcast);
        cleanup.extend(self.remove_room_buffs_for_source(room_id, guid));
        if let Some(missiles) = self.aoi_missiles.get(&room_id) {
            cleanup.extend(
                missiles.replay.values()
                    .filter(|missile| missile.owner == guid && crate::arena::combat::missile_action::is_player_guided(missile.weapon))
                    .map(|missile| crate::arena_messages::missile_out_aoi(missile.bullet_id, false)),
            );
        }
        if !cleanup.is_empty() {
            let recipients: Vec<_> = self
                .rooms
                .get(room_id)
                .map(|room| {
                    room.members
                        .iter()
                        .filter(|(_, member)| {
                            member.entered && member.player.id.get() as u64 != guid
                        })
                        .map(|(ticket, _)| *ticket)
                        .collect()
                })
                .unwrap_or_default();
            for ticket in recipients {
                self.deliver(ticket, cleanup.clone())?;
            }
        }
        self.arena_chat.leave(room_id, guid);
        if let Some(mode) = self.mode_matches.get_mut(&room_id) {
            mode.remove(guid);
        }
        let outbound = match self.voice.leave(room_id, guid) {
            Ok(outbound) => outbound,
            Err(VoiceError::NotInRoom) => Vec::new(),
            Err(_) => return Err(IdentityError::Protocol),
        };
        if self
            .rooms
            .get(room_id)
            .is_some_and(|room| room.members.len() <= 1)
        {
            self.combat_buffs.remove(&room_id);
            self.shield_hit_last.retain(|key, _| key.0 != room_id);
            self.auto_gun_last_hit.retain(|key, _| key.0 != room_id);
            self.auto_gun_notes.retain(|key| key.0 != room_id);
        }
        let no_missiles = if let Some(missiles) = self.aoi_missiles.get_mut(&room_id) {
            missiles.replay.retain(|_, missile| missile.owner != guid);
            missiles.guided.remove_owner(guid);
            missiles.replay.is_empty() && missiles.guided.is_empty()
        } else {
            false
        };
        if no_missiles {
            self.aoi_missiles.remove(&room_id);
        }
        let mut response: Vec<_> = tether
            .targeted
            .into_iter()
            .map(|frame| encoded_response(frame.body))
            .collect();
        response.extend(self.relay_outbound(guid, outbound)?);
        Ok(response)
    }

    /// Remove placed skill objects and return the Game397/Game21/Game1622
    /// frames every remaining client needs. `owner=None` clears the room.
    fn take_skill_frames(
        &mut self,
        room_id: crate::arena::RoomId,
        owner: Option<u64>,
        transient_only: bool,
    ) -> Vec<Vec<u8>> {
        let Some(placed) = self.skill_placements.get_mut(&room_id) else {
            return Vec::new();
        };
        let items = match owner {
            Some(owner) if transient_only => placed.remove_transient_owner(owner),
            Some(owner) => placed.remove_owner(owner),
            None => placed.remove_all(),
        };
        let empty = placed.is_empty();
        if empty {
            self.skill_placements.remove(&room_id);
        }
        items
            .iter()
            .map(crate::arena_skills::PlacedItem::delete_frame)
            .collect()
    }

    /// Resolve a successful 3041 into either a buff application or a precise
    /// blocked reason. The existing 1047/366/1044 frames stay untouched.
    fn combat_buff_decision(
        catalog: &crate::arena::combat::CombatCatalog,
        room: &crate::arena::ArenaRoom,
        ticket: crate::arena::MemberId,
        request: &crate::arena::combat::CombatRequest,
        output: &crate::arena::combat::CombatOutput,
    ) -> Option<CombatBuffDecision> {
        let crate::arena::combat::CombatRequest::Skill { block_guid, .. } = request else {
            return None;
        };
        if !frames_contain_block(&output.owner, 1047, *block_guid) {
            return None;
        }
        let member = room.members.get(&ticket)?;
        let block = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == *block_guid)?;
        let weapon = catalog.weapon(
            crate::blueprints::garage_mode(member.plan.id),
            block,
            crate::arena::combat::EquipmentControl::Player,
        )?;
        let skill_type = weapon.config.skill_type.as_deref()?;
        let skill = BuffSkill::from_skill_type(skill_type).ok()?;
        // These skills select and check their targets in their own room handlers.
        if matches!(skill, BuffSkill::Magnet | BuffSkill::Emp | BuffSkill::BlackHole)
            || identity_frost::manages(block.block_type, weapon.weapon_type_id)
            || identity_smoke_11030::manages(block.block_type, weapon.weapon_type_id)
            || identity_nightingale_1011::manages(block.block_type, weapon.weapon_type_id)
            || identity_healer::manages(block.block_type, weapon.weapon_type_id)
        {
            return None;
        }
        let Some(timing) = recovered_buff_timing(weapon.weapon_type_id) else {
            return Some(CombatBuffDecision::Blocked {
                skill: skill.skill_type(),
                reason: "official persist_time row missing",
            });
        };
        if timing.skill != skill {
            return Some(CombatBuffDecision::Blocked {
                skill: skill.skill_type(),
                reason: "recovered timing row disagrees with catalog skill_type",
            });
        }
        if let Some(reason) = timing.blocked {
            return Some(CombatBuffDecision::Blocked {
                skill: skill.skill_type(),
                reason,
            });
        }
        // `combat_status::official_info_buff` carries the recovered
        // `4011012 -> 11012` / `4011042 -> 11042` aliases, so the weapon id
        // resolves to the canonical `info_buff` key.
        let Some(type_id) = official_buff_type(catalog, weapon.weapon_type_id) else {
            return Some(CombatBuffDecision::Blocked {
                skill: skill.skill_type(),
                reason: "no official info_buff key or addbuff buff_type",
            });
        };

        let source = member.player.id.get() as u64;
        let source_team = arena_skills::team_of(room, source);
        let (targets, team_scope) = match skill {
            BuffSkill::Camouflage | BuffSkill::Phantom => {
                (vec![(source, source_team)], TeamScope::SameTeam)
            }
            // Official s4 carries 2013020 as a self-only 324: the caster's
            // blocking tank is the buff target. The original heal amount is
            // not in any recovered action row, so only the documented
            // `spec_perm` state is settled here.
            BuffSkill::Healer => (vec![(source, source_team)], TeamScope::SameTeam),
            BuffSkill::Magnet => return None,
            _ => {
                return Some(CombatBuffDecision::Blocked {
                    skill: skill.skill_type(),
                    reason: "recovered row has no target radius",
                });
            }
        };

        let skin_type = arena_skills::block_skin_type(&member.plan, *block_guid);
        let row = SkillRow {
            type_id: Some(weapon.weapon_type_id),
            skill_type: Some(skill_type.to_owned()),
            component: weapon.config.component.clone(),
            persist_time: Some(timing.persist_time),
            cd: weapon.config.cd,
            delay_cd: Some(weapon.config.delay_cd),
            cd_with_left_time: None,
            skill_cancel: None,
            target_radius: timing.target_radius,
        };
        let params = SkillParams {
            skin_type,
            // None of these nine rows carries a numeric strength, damage or
            // heal amount, so no intensity is invented. The team relation is
            // the same explicit policy that selected `targets` above.
            team_scope: Some(team_scope),
        };
        let addbuff_type = official_addbuff_type(catalog, weapon.weapon_type_id);
        match SkillEffectSpec::from_official_rows(&row, addbuff_type, params) {
            Ok(mut spec) if spec.buff.map(|buff| buff.type_id) == Some(type_id) => {
                // `info_buff.last_time` is the state window. Rows whose value
                // is the 999 s "until removed" sentinel (2013010 black hole,
                // 11030 smoke) have no standalone duration, so they keep the
                // skill phase that the verified room behaviour used.
                if let Some(buff) = spec.buff.as_mut()
                    && buff.duration >= 999.0
                {
                    buff.duration = timing.persist_time;
                }
                Some(CombatBuffDecision::Apply(CombatBuffCast {
                    source,
                    targets,
                    skin_type,
                    block_guid: *block_guid,
                    spec,
                }))
            }
            Ok(_) => Some(CombatBuffDecision::Blocked {
                skill: skill.skill_type(),
                reason: "resolved 324 type disagrees with the official info_buff row",
            }),
            Err(error) => {
                eprintln!(
                    "combat buff row rejected skill={skill_type} type={type_id} error={error}"
                );
                Some(CombatBuffDecision::Blocked {
                    skill: skill.skill_type(),
                    reason: "official skill row failed buff validation",
                })
            }
        }
    }

    /// Apply the persistent phase of `skill_light_box`. The native request is
    /// only 3041; its two start-action rows add/remove `1204001`. We use the
    /// recovered phase cooldowns and publish Game324/325 plus Game1215
    /// phase state to every observer.
    /// A too-early click is converted back to the native failure response so
    /// the client does not keep a second local phase that the server rejected.
    fn light_box_toggle(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        request: &crate::arena::combat::CombatRequest,
        result: &mut crate::arena::combat::CombatOutput,
    ) -> Result<Option<Vec<Vec<u8>>>, IdentityError> {
        let crate::arena::combat::CombatRequest::Skill { block_guid, .. } = request else {
            return Ok(None);
        };
        if !frames_contain_block(&result.owner, 1047, *block_guid) {
            return Ok(None);
        }
        let resolved = {
            let Some(room) = self.rooms.get(room_id) else {
                return Ok(None);
            };
            let Some(member) = room.members.get(&ticket) else {
                return Ok(None);
            };
            let Some(block) = member.plan.plan.iter().find(|block| block.id == *block_guid) else {
                return Ok(None);
            };
            let Some(weapon) = self.config.combat.weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                crate::arena::combat::EquipmentControl::Player,
            ) else {
                return Ok(None);
            };
            if weapon.config.skill_type.as_deref() != Some("skill_light_box") {
                return Ok(None);
            }
            let Some(cd_on) = weapon.config.cd_1 else {
                eprintln!("light box blocked: official cd_1 missing");
                return Ok(None);
            };
            let cd_off = weapon.config.cd_2.unwrap_or(cd_on);
            (
                member.player.id.get() as u64,
                arena_skills::block_skin_type(&member.plan, *block_guid),
                cd_on,
                cd_off,
            )
        };
        let (owner, skin_type, cd_on, cd_off) = resolved;
        // `start_action_1/2` name addbuff_1204001/delbuff_1204001. This is the
        // exact `info_buff` key consumed by the native client.
        let config = combat_toggle::ToggleConfig {
            type_id: 1_204_001,
            skin_type,
            cd_on,
            cd_off,
        };
        let now = Instant::now();
        let now_unix = unix_millis()? as f64 / 1000.0;
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(now_unix));
        match state.toggles.toggle(owner, *block_guid, config, now) {
            Ok(buff_frame) => {
                let enabled = state.toggles.is_enabled(owner, *block_guid);
                let mut frames = vec![buff_frame];
                frames.extend(identity_light_box::phase_frames(*block_guid, enabled)
                    .map_err(|_| IdentityError::Protocol)?);
                identity_light_box::mark_cooldown(
                    &mut self.weapon_cd_gate, room_id, owner, *block_guid, &state.toggles, now,
                );
                Ok(Some(frames))
            }
            Err(combat_toggle::ToggleError::Cooldown) => {
                result
                    .owner
                    .retain(|frame| frame != &combat_block_frame(1047, *block_guid));
                result
                    .observers
                    .retain(|frame| frame != &combat_block_frame(366, *block_guid));
                result.owner.push(combat_block_frame(1046, *block_guid));
                eprintln!("light box phase rejected: cooldown blockGuid={block_guid}");
                Ok(None)
            }
            Err(combat_toggle::ToggleError::InvalidCooldown) => {
                eprintln!("light box blocked: official cd_1/cd_2 invalid");
                Ok(None)
            }
        }
    }

    fn apply_room_buff(
        &mut self,
        room_id: crate::arena::RoomId,
        cast: &CombatBuffCast,
        target: u64,
    ) -> Result<Option<Vec<u8>>, IdentityError> {
        let Some(buff) = cast.spec.buff else {
            return Ok(None);
        };
        let now = unix_millis()? as f64 / 1000.0;
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(None);
        };
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(now));
        // `handle_request` already accepted the cast and armed the room's
        // `SkillState.ready_at`. The runtime keeps its own projection of the
        // same `info_skill.cd`; a disagreement is logged instead of turning an
        // accepted cast into a phantom success.
        let block = SkillBlock {
            owner: cast.source,
            block_guid: cast.block_guid,
        };
        match state.runtime.begin_block_cast(block, &cast.spec, Instant::now()) {
            Ok(_) => {}
            Err(SkillRuntimeError::Effect(
                crate::combat_skill_effects::SkillEffectError::Cooldown { remaining },
            )) => eprintln!(
                "combat buff cd projection differs room={room_id} block={} remaining={remaining}",
                cast.block_guid
            ),
            Err(error) => {
                eprintln!(
                    "combat buff cast rejected room={room_id} block={} error={error}",
                    cast.block_guid
                );
                return Ok(None);
            }
        }
        // `room_participants` supplies the authoritative pose/liveness; the
        // team column keeps the same `combat_teams` fallback the target search
        // used, so a room without a populated team map is not re-judged here.
        let mut participants = crate::combat_skill_runtime::room_participants(room);
        for participant in &mut participants {
            participant.team = Some(arena_skills::team_of(room, participant.guid));
        }
        let (Some(source), Some(target_participant)) = (
            participants
                .iter()
                .find(|participant| participant.guid == cast.source)
                .copied(),
            participants
                .iter()
                .find(|participant| participant.guid == target)
                .copied(),
        ) else {
            return Ok(None);
        };
        let event = match state.runtime.apply_participant_effect(
            &source,
            &target_participant,
            &buff,
            Reapply::Refresh,
        ) {
            Ok(event) => event,
            Err(error) => {
                eprintln!(
                    "combat buff ignored room={room_id} target={target} type={} error={error}",
                    buff.type_id
                );
                return Ok(None);
            }
        };
        let Some(event) = event else {
            return Ok(None);
        };
        state.origins.insert(
            RoomBuffKey {
                target,
                type_id: buff.type_id,
                skin_type: cast.skin_type,
            },
            RoomBuffOrigin {
                source: cast.source,
                block_guid: cast.block_guid,
            },
        );
        self.sync_room_spec_perms(room_id);
        Ok(Some(event.frame()))
    }

    fn record_room_buff_blocked(
        &mut self,
        room_id: crate::arena::RoomId,
        skill: &'static str,
        reason: &'static str,
    ) -> Result<(), IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        let state = self
            .combat_buffs
            .entry(room_id)
            .or_insert_with(|| RoomCombatBuffs::new(now));
        if state.blocked.insert(skill) {
            eprintln!("combat buff blocked room={room_id} skill={skill} reason={reason}");
        }
        Ok(())
    }

    /// Blocks that own an ultimate HUD button in the recovered `info_skill`
    /// rows: the `weapon_ult` family plus the `weapon_shield_ult` energy
    /// ledger. Game371 lists exactly these block GUIDs for one tank.
    fn ult_button_blocks(
        member: &crate::arena::ArenaMember,
        catalog: &crate::arena::combat::CombatCatalog,
        match_type: u16,
    ) -> Vec<u64> {
        let garage = crate::blueprints::garage_mode(member.plan.id);
        member
            .plan
            .plan
            .iter()
            .filter(|block| {
                let Some(weapon) =
                    catalog.weapon(garage, block, crate::arena::combat::EquipmentControl::Player)
                else {
                    return false;
                };
                matches!(
                    weapon.config.weapon_component.as_deref(),
                    Some("weapon_ult" | "weapon_shield_ult")
                ) || (block.block_type == crate::arena_cluster_tracker::SHOWROOM_TYPE
                    && weapon.weapon_type_id == crate::arena_cluster_tracker::SHOWROOM_TYPE)
                    || (matches!(match_type, 1200..=1202)
                        && identity_cluster_tracker::is_mode_variant(block.block_type, weapon.weapon_type_id))
            })
            .map(|block| block.id)
            .collect()
    }

    /// Entry-time combat state the original server replays to a scene ACK:
    ///
    /// * Game323: this member's active Buff type ids to the whole room (same
    ///   audience as every 324). No Buff, no frame.
    /// * Game371: one readiness frame per entered tank. Blocks are its
    ///   ultimate-button GUIDs; `is_ready` comes from the existing energy
    ///   ledger and is never synthesized.
    /// * Game392: this member's still-running continuous force windows, so the
    ///   client re-applies them after a scene reload or reconnect.
    ///
    /// Returns `(room-wide frames, entering-member-only frames)`. The scene ACK
    /// runs with the session taken out of `game_sessions`, so the caller
    /// delivers them from the next room tick.
    fn entry_combat_state_bodies(
        &self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
    ) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let Some(room) = self.rooms.get(room_id) else {
            return (Vec::new(), Vec::new());
        };
        let Some(guid) = room
            .members
            .get(&ticket)
            .map(|member| member.player.id.get() as u64)
        else {
            return (Vec::new(), Vec::new());
        };
        let types: Vec<u32> = self
            .combat_buffs
            .get(&room_id)
            .map(|state| {
                state
                    .origins
                    .keys()
                    .filter(|key| key.target == guid)
                    .map(|key| key.type_id)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let mut room_frames = Vec::new();
        if !types.is_empty() {
            room_frames.push(crate::arena_messages::combat_sync_buff_player(guid, &types));
        }
        room_frames.extend(
            room.members
                .values()
                .filter(|member| member.entered && !member.dismantled)
                .map(|member| {
                    let ready = member
                        .skills
                        .values()
                        .any(crate::arena::combat::SkillState::ultimate_ready)
                        || room.cluster_showroom_energy.ready_owner(member.player.id.get() as u64)
                        || (room.copy_tanks.active_ultimate_ready_owner(member.player.id.get() as u64)
                            && identity_copy_tank::copied_cluster_button(member, &self.config.combat, room.match_type()).is_some());
                    crate::arena_messages::skill_ult_ready_state_sync(
                        member.player.id.get() as u64,
                        &Self::ult_button_blocks(member, &self.config.combat, room.match_type()),
                        u8::from(ready),
                    )
                }),
        );
        // The 392 windows are the member's own; only its client re-applies them.
        let mut own_frames: Vec<Vec<u8>> = room
            .forces
            .values()
            .filter(|force| force.owner == ticket && force.ended_at.is_none())
            .filter_map(|force| {
                force.window.as_ref().map(|window| {
                    crate::arena_messages::sync_server_continuous_force(
                        window.force_id,
                        window.direction,
                        window.position,
                        window.decrease_rate,
                        window.frame_begin,
                        window.frame_end,
                    )
                })
            })
            .collect();
        own_frames.extend(room.cluster_showroom_energy.snapshot(ticket));
        own_frames.extend(crate::arena_emp_silence::RoomEmpSilence::active_frames(
            room,
            Instant::now(),
        ));
        (room_frames, own_frames)
    }

    fn broadcast_room(
        &mut self,
        room_id: crate::arena::RoomId,
        body: Vec<u8>,
        except: Option<crate::arena::MemberId>,
    ) -> Result<(), IdentityError> {
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .map(|room| {
                room.members
                    .iter()
                    .filter(|(ticket, member)| {
                        member.entered && except.is_none_or(|except| **ticket != except)
                    })
                    .map(|(ticket, _)| *ticket)
                    .collect()
            })
            .unwrap_or_default();
        for ticket in recipients {
            self.deliver(ticket, vec![body.clone()])?;
        }
        Ok(())
    }

    /// Rebuild the room's permission projection from the single buff runtime.
    /// The runtime remains the source of `info_buff` state and durations; this
    /// room copy lets HP settlement consult permissions without owning a second
    /// buff clock.
    fn sync_room_spec_perms(&mut self, room_id: crate::arena::RoomId) {
        let projected = match (self.combat_buffs.get(&room_id), self.rooms.get(room_id)) {
            (Some(state), Some(room)) => {
                crate::combat_skill_runtime::room_participants(room)
                    .into_iter()
                    .filter_map(|participant| {
                        let permissions = state.runtime.spec_perms(participant.guid);
                        (!permissions.is_empty()).then_some((participant.guid, permissions))
                    })
                    .collect()
            }
            _ => BTreeMap::new(),
        };
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.spec_perms = projected;
            let permissions = &room.spec_perms;
            room.invisible_visible_until.retain(|guid, _| {
                permissions
                    .get(guid)
                    .is_some_and(|values| {
                        values.contains(&crate::combat_status::COMBAT_SPEC_INVISIBLE)
                    })
            });
        }
    }

    fn remove_room_buffs_for_block(
        &mut self,
        room_id: crate::arena::RoomId,
        source: u64,
        block_guid: u64,
    ) -> Vec<Vec<u8>> {
        let frames = if let Some(state) = self.combat_buffs.get_mut(&room_id) {
            let keys: Vec<_> = state
                .origins
                .iter()
                .filter(|(_, origin)| origin.source == source && origin.block_guid == block_guid)
                .map(|(key, _)| *key)
                .collect();
            let mut frames = Vec::with_capacity(keys.len());
            for key in keys {
                state.origins.remove(&key);
                if let Some(event) =
                    state
                        .runtime
                        .remove_effect(key.target, key.type_id, key.skin_type)
                {
                    frames.push(event.frame());
                }
            }
            frames.extend(state.toggles.remove_block(source, block_guid));
            frames
        } else {
            Vec::new()
        };
        self.sync_room_spec_perms(room_id);
        frames
    }

    fn remove_room_buffs_for_source(
        &mut self,
        room_id: crate::arena::RoomId,
        source: u64,
    ) -> Vec<Vec<u8>> {
        let frames = if let Some(state) = self.combat_buffs.get_mut(&room_id) {
            state.origins.retain(|_, origin| origin.source != source);
            let mut frames: Vec<_> = state
                .runtime
                .remove_source(source)
                .iter()
                .map(crate::combat_skill_effects::EffectEvent::frame)
                .collect();
            frames.extend(state.toggles.remove_owner(source));
            frames
        } else {
            Vec::new()
        };
        self.sync_room_spec_perms(room_id);
        frames
    }

    fn advance_combat_buffs(
        &mut self,
        room_id: crate::arena::RoomId,
        elapsed_seconds: f32,
    ) -> Result<(), IdentityError> {
        let events = {
            let Some(room) = self.rooms.get(room_id) else {
                return Ok(());
            };
            let Some(state) = self.combat_buffs.get_mut(&room_id) else {
                return Ok(());
            };
            let events = state
                .runtime
                .tick_room(room, elapsed_seconds)
                .map_err(|_| IdentityError::Protocol)?;
            for event in &events {
                if matches!(
                    event.kind,
                    crate::combat_skill_effects::EffectEventKind::Removed
                        | crate::combat_skill_effects::EffectEventKind::Expired
                ) {
                    state.origins.remove(&RoomBuffKey {
                        target: event.target,
                        type_id: event.type_id,
                        skin_type: event.skin_type,
                    });
                }
            }
            events
        };
        self.sync_room_spec_perms(room_id);
        if events.is_empty() {
            return Ok(());
        }
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .map(|room| {
                room.members
                    .iter()
                    .filter(|(_, member)| member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect()
            })
            .unwrap_or_default();
        for event in events {
            let body = event.frame();
            for ticket in &recipients {
                self.deliver(*ticket, vec![body.clone()])?;
            }
        }
        Ok(())
    }

    fn tick_combat_buffs(&mut self, now: f64) -> Result<(), IdentityError> {
        let active: BTreeSet<_> = self.rooms.ids().into_iter().collect();
        self.combat_buffs
            .retain(|room_id, _| active.contains(room_id));
        for room_id in active {
            let Some(state) = self.combat_buffs.get(&room_id) else {
                continue;
            };
            let elapsed = (now - state.last_tick).max(0.0) as f32;
            if let Some(state) = self.combat_buffs.get_mut(&room_id) {
                state.last_tick = now;
            }
            if elapsed > 0.0 {
                self.advance_combat_buffs(room_id, elapsed)?;
            }
        }
        Ok(())
    }

    /// Publish Game379 when a block leaves its recovered `cd`/fire-cadence
    /// window. The original trace only ever carries `in_cd=0`, so only the
    /// recovery edge is sent, once per flip.
    fn tick_weapon_cd_state(&mut self, now: Instant) -> Result<(), IdentityError> {
        let mut deliveries: Vec<([u8; 32], Vec<Vec<u8>>)> = Vec::new();
        let mut next = BTreeMap::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let toggles = self.combat_buffs.get(&room_id).map(|state| &state.toggles);
            let mut bodies: Vec<_> = crate::arena_emp_silence::RoomEmpSilence::tick(room, now)
                .into_iter()
                .map(|frame| frame.body)
                .collect();
            for (ticket, member) in &mut room.members {
                if !member.entered || member.dismantled {
                    continue;
                }
                let guid = member.player.id.get() as u64;
                for (block_guid, state) in &mut member.skills {
                    if let Some(body) = state.take_emp_cooldown_start(now, *block_guid) {
                        // The archived owner received Game1044 followed by
                        // Game352 for this block on the same phase edge.
                        let finish = crate::arena::combat::block_message(352, *block_guid);
                        deliveries.push((*ticket, vec![body, finish]));
                    }
                    if state.take_timed_skill_finish(now) {
                        deliveries.push((
                            *ticket,
                            vec![crate::arena::combat::block_message(352, *block_guid)],
                        ));
                    }
                    let key = (room_id, guid, *block_guid);
                    let in_cd = state.in_cooldown(now)
                        || identity_light_box::in_cooldown(toggles, guid, *block_guid, now)
                        || room.aero_toggles.in_cooldown(guid, *block_guid, now);
                    if !in_cd && self.weapon_cd_gate.get(&key) == Some(&true) {
                        bodies.push(crate::arena_messages::weapon_cd_state(
                            guid, *block_guid, 0,
                        ));
                    }
                    next.insert(key, in_cd);
                }
            }
            if bodies.is_empty() {
                continue;
            }
            for (ticket, member) in &room.members {
                if member.entered && !member.dismantled {
                    deliveries.push((*ticket, bodies.clone()));
                }
            }
        }
        self.weapon_cd_gate = next;
        for (ticket, bodies) in deliveries {
            if self.game_sessions.contains_key(&ticket) {
                self.deliver(ticket, bodies)?;
            }
        }
        Ok(())
    }

    /// Deliver one deferred scene-ACK combat snapshot: the room-wide 323/371
    /// bodies go to every entered member, and the entering client additionally
    /// receives its own 392 force windows.
    fn deliver_entry_combat_state(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
    ) -> Result<(), IdentityError> {
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(());
        };
        if !room
            .members
            .get(&ticket)
            .is_some_and(|member| member.entered)
        {
            return Ok(());
        }
        let recipients: Vec<crate::arena::MemberId> = room
            .members
            .iter()
            .filter(|(_, member)| member.entered && !member.dismantled)
            .map(|(recipient, _)| *recipient)
            .collect();
        let (room_frames, mut entrant_state) = self.entry_combat_state_bodies(room_id, ticket);
        entrant_state.extend(room.aero_toggles.entry_frames(room).map_err(|_| IdentityError::Protocol)?);
        if room_frames.is_empty() && entrant_state.is_empty() {
            return Ok(());
        }
        for recipient in recipients {
            let mut frames = room_frames.clone();
            if recipient == ticket {
                frames.extend(entrant_state.iter().cloned());
            }
            if !frames.is_empty() && self.game_sessions.contains_key(&recipient) {
                self.deliver(recipient, frames)?;
            }
        }
        Ok(())
    }

    /// Deliver the scene-ACK combat snapshot deferred by one tick.
    fn flush_entry_combat_state(&mut self) -> Result<(), IdentityError> {
        let pending = std::mem::take(&mut self.entry_state_pending);
        for (room_id, ticket) in pending {
            self.deliver_entry_combat_state(room_id, ticket)?;
        }
        Ok(())
    }

    /// Re-broadcast Game371 when a tank's ultimate energy crosses from the
    /// never-ready side to ready. Entry already sends the snapshot; this only
    /// reports the flip, so a closed HUD learns about it without a new stream.
    fn tick_ult_ready_state(&mut self) -> Result<(), IdentityError> {
        let mut deliveries: Vec<([u8; 32], Vec<Vec<u8>>)> = Vec::new();
        let mut next = BTreeMap::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let mut bodies = Vec::new();
            for member in room.members.values() {
                if !member.entered || member.dismantled {
                    continue;
                }
                let guid = member.player.id.get() as u64;
                let ready = member
                    .skills
                    .values()
                    .any(crate::arena::combat::SkillState::ultimate_ready)
                    || room.cluster_showroom_energy.ready_owner(guid)
                    || (room.copy_tanks.active_ultimate_ready_owner(guid)
                        && identity_copy_tank::copied_cluster_button(member, &self.config.combat, room.match_type()).is_some());
                let key = (room_id, guid);
                if ready && self.ult_ready_gate.get(&key) == Some(&false) {
                    bodies.push(crate::arena_messages::skill_ult_ready_state_sync(
                        guid,
                        &Self::ult_button_blocks(member, &self.config.combat, room.match_type()),
                        1,
                    ));
                }
                next.insert(key, ready);
            }
            if bodies.is_empty() {
                continue;
            }
            for (ticket, member) in &room.members {
                if member.entered && !member.dismantled {
                    deliveries.push((*ticket, bodies.clone()));
                }
            }
        }
        self.ult_ready_gate = next;
        for (ticket, bodies) in deliveries {
            if self.game_sessions.contains_key(&ticket) {
                self.deliver(ticket, bodies)?;
            }
        }
        Ok(())
    }

    fn starter_account(&self, player: PlayerId) -> Result<(), IdentityError> {
        let starter = &self.config.starter_blueprint;
        let record = crate::blueprints::BlueprintRecord {
            id: starter.id,
            native_data: crate::trial_messages::encode_blueprint_static_data(starter)
                .map_err(|_| IdentityError::Protocol)?,
        };
        self.store
            .seed_starter_blueprint(player, &record)
            .map_err(IdentityError::Store)?;
        if self
            .store
            .selected_blueprint(player, crate::arena::STARTER_GARAGE_MODE)
            .map_err(IdentityError::Store)?
            .is_none()
        {
            self.store
                .select_blueprint(player, crate::arena::STARTER_GARAGE_MODE, starter.id)
                .map_err(IdentityError::Store)?;
        }
        if self
            .store
            .active_combat_blueprint(player)
            .map_err(IdentityError::Store)?
            .is_none()
        {
            let index = self
                .store
                .selected_blueprint(player, crate::arena::STARTER_GARAGE_MODE)
                .map_err(IdentityError::Store)?
                .ok_or(IdentityError::Protocol)?;
            self.store
                .select_combat_blueprint(player, index)
                .map_err(IdentityError::Store)?;
        }
        Ok(())
    }

    fn stored_plan(
        &self,
        player: PlayerId,
        index: u32,
    ) -> Result<crate::trial_messages::StaticBlueprintData, IdentityError> {
        let records = self
            .store
            .blueprints(player, crate::blueprints::garage_mode(index))
            .map_err(IdentityError::Store)?;
        let record = records
            .iter()
            .find(|record| record.id == index)
            .ok_or(IdentityError::Protocol)?;
        crate::blueprint_codec::decode_static_blueprint(&record.native_data)
            .map_err(|_| IdentityError::Protocol)
    }

    /// Bind the native HUD skill plan for every combat entry path. Saved
    /// blueprints may carry an empty or stale plan, so the server resolves the
    /// recovered weapon rows again before building Game1000.
    fn bind_combat_entry_plan(
        &self,
        plan: crate::trial_messages::StaticBlueprintData,
    ) -> crate::trial_messages::StaticBlueprintData {
        self.config.combat.with_default_skill_plan(&plan)
    }

    fn starter_skill_marker(&self, player: PlayerId) -> Result<Option<u32>, IdentityError> {
        let starter = &self.config.starter_blueprint;
        if !self
            .store
            .is_starter_blueprint(player, starter.id)
            .map_err(IdentityError::Store)?
        {
            return Ok(None);
        }
        let record = self.stored_plan(player, starter.id)?;
        Ok((record == *starter && record.skill_plan.is_empty()).then_some(starter.id))
    }

    fn arena_starter_skill_marker(
        &self,
        player: PlayerId,
        room_id: crate::arena::RoomId,
    ) -> Result<Option<u32>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        if identity_football_garage::is_football_match(
            room.match_type(),
            room.party_editor.is_some(),
        ) {
            return Ok(None);
        }
        self.starter_skill_marker(player)
    }

    fn issue_ticket(
        &mut self,
        player: PlayerId,
        stage: TicketStage,
        client_ip: Option<IpAddr>,
    ) -> Result<[u8; 32], IdentityError> {
        let mut ticket = [0u8; 32];
        getrandom::fill(&mut ticket).map_err(|_| IdentityError::Random)?;
        self.tickets.insert(
            ticket,
            TicketGrant {
                player,
                stage,
                client_ip,
            },
        );
        Ok(ticket)
    }

    fn ticket_for(
        &self,
        raw: &[u8],
        stage: TicketStage,
        bound_player: Option<PlayerId>,
    ) -> Result<([u8; 32], PlayerId, Option<IpAddr>), IdentityError> {
        let ticket: [u8; 32] = raw.try_into().map_err(|_| IdentityError::InvalidTicket)?;
        let grant = *self
            .tickets
            .get(&ticket)
            .ok_or(IdentityError::InvalidTicket)?;
        if grant.stage != stage || bound_player.is_some_and(|id| id != grant.player) {
            return Err(IdentityError::InvalidTicket);
        }
        self.enabled(grant.player)?;
        Ok((ticket, grant.player, grant.client_ip))
    }

    fn random_login_id() -> Result<u64, IdentityError> {
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).map_err(|_| IdentityError::Random)?;
        Ok(u64::from_be_bytes(raw) | 1)
    }

    /// Processes one decrypted NeoX message. Only the outer runtime encrypts it.
    pub fn handle_frame(
        &mut self,
        connection: &mut ConnectionState,
        frame: &ClearFrame,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let (message_id, used) =
            wire::decode_message_id(&frame.body).ok_or(IdentityError::Protocol)?;
        let payload = &frame.body[used..];
        if connection.channel == Channel::Game {
            return self.handle_game_frame(connection, frame, message_id, payload);
        }
        let heartbeat_reply = match (connection.channel, message_id) {
            (Channel::Auth, 203) => Some(201),
            (Channel::Login, 205) => Some(206),
            _ => None,
        };
        if let Some(reply_id) = heartbeat_reply {
            if !payload.is_empty() {
                return Err(IdentityError::Protocol);
            }
            return Ok(vec![response(reply_id, Vec::new())?]);
        }
        match (connection.channel, message_id) {
            (Channel::Auth, 200) => self.auth_verify(connection, payload),
            (Channel::Auth, 204) => self.auth_route(connection, payload),
            (Channel::Auth, 205) => self.auth_invite_code(connection, payload),
            (Channel::Login, 200) => self.login_version(connection, payload),
            (Channel::Login, 213) => self.login_reconnect(connection, payload),
            (Channel::Login, 222) => self.login_verify_ticket(connection, payload),
            (Channel::Login, 204) => self.login_char(connection, payload),
            (Channel::Login, 227) => self.login_ntp(payload),
            _ => Err(IdentityError::Protocol),
        }
    }

    fn handle_game_frame(
        &mut self,
        connection: &mut ConnectionState,
        frame: &ClearFrame,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if matches!(message_id, 1 | 12) {
            if frame.sequence != 0 {
                return Err(IdentityError::Protocol);
            }
            if message_id == 12 {
                return self.game_reconnect(connection, payload);
            }
            let mut output = self.game_connect(connection, payload)?;
            let binding = connection.game_binding.ok_or(IdentityError::WrongPhase)?;
            let game = self
                .game_sessions
                .get_mut(&binding.ticket)
                .and_then(Option::as_mut)
                .ok_or(IdentityError::WrongPhase)?;
            Self::save_game_output(game, &mut output, self.native_physics_qa)?;
            return Ok(output);
        }
        let binding = connection.game_binding.ok_or(IdentityError::WrongPhase)?;
        // The outer identity lock covers this temporary take. The map node and
        // its allocation stay in place, so a gameplay message does not churn
        // `BTreeMap` storage before and after every handler.
        let mut game = self
            .game_sessions
            .get_mut(&binding.ticket)
            .and_then(Option::take)
            .ok_or(IdentityError::WrongPhase)?;
        let result = if binding.generation != game.generation {
            Err(IdentityError::WrongPhase)
        } else {
            self.process_game_frame(&mut game, frame, message_id, payload)
        };
        if let (Some(qa), Ok(frames)) = (self.native_physics_qa, &result) {
            qa.observe_outbound(game.player, frames);
        }
        let slot = self
            .game_sessions
            .get_mut(&binding.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        *slot = Some(game);
        self.flush_private_kicks()?;
        result
    }

    fn save_game_output(
        game: &mut GameSession,
        output: &mut [ClearFrame],
        native_physics_qa: Option<identity_native_physics_qa::NativePhysicsQa>,
    ) -> Result<(), IdentityError> {
        if let Some(qa) = native_physics_qa {
            qa.apply_tank_override(game.player, output);
        }
        for frame in output {
            let (id, _) = wire::decode_message_id(&frame.body).ok_or(IdentityError::Protocol)?;
            // IDL `save:false` frames (heartbeat, frame counter, physics,
            // login replies) never consume the saved replay cursor.
            if matches!(
                id,
                15 | 50
                    | 52
                    | 56
                    | 102
                    | 103
                    | 108
                    | 221
                    | 583
                    | 1502
                    | crate::social_messages::C_CHILD_SYNC
            ) {
                continue;
            }
            if game.next_sequence > wire::MAX_HEADER_VALUE {
                return Err(IdentityError::Protocol);
            }
            frame.sequence = game.next_sequence;
            game.unconfirmed.insert(frame.sequence, frame.clone());
            game.next_sequence += 1;
        }
        Ok(())
    }

    fn game_social_message(
        &mut self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Option<Vec<ClearFrame>>, IdentityError> {
        use crate::social_messages as messages;

        let guid = game.player.get() as u64;
        let now = unix_millis()?;
        let social_result = match self.social.as_mut() {
            Some(social) => Some(social.handle(guid, message_id, payload, now)),
            None => None,
        };
        match social_result {
            Some(Ok(Some(outbound))) => return self.relay_outbound(guid, outbound).map(Some),
            Some(Ok(None)) | None => {}
            Some(Err(crate::social::SocialError::Muted(seconds))) => {
                return self
                    .relay_outbound(
                        guid,
                        vec![Outbound::new(
                            guid,
                            penalty_gate::gm_sync_frame(penalty_gate::now_seconds(), seconds),
                        )],
                    )
                    .map(Some);
            }
            Some(Err(error)) => return Err(IdentityError::Social(error)),
        }

        let Some(room_id) = game.arena.filter(|_| game.arena.is_some()) else {
            return Ok(None);
        };
        if !self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .is_some_and(|member| member.entered)
        {
            return Ok(None);
        }
        match self
            .arena_chat
            .handle(room_id, guid, message_id, payload, now)
        {
            Ok(Some(outbound)) => return self.relay_outbound(guid, outbound).map(Some),
            Ok(None) => {}
            Err(crate::arena_chat::ArenaChatError::Muted(seconds)) => {
                return self
                    .relay_outbound(
                        guid,
                        vec![Outbound::new(
                            guid,
                            penalty_gate::gm_sync_frame(penalty_gate::now_seconds(), seconds),
                        )],
                    )
                    .map(Some);
            }
            Err(_) => return Err(IdentityError::Protocol),
        }

        let outbound = match message_id {
            messages::S_CCMINI_JOIN_STREAM => {
                let stream_id =
                    messages::decode_stream_id(payload).map_err(|_| IdentityError::Protocol)?;
                match self.voice.create_room(
                    room_id,
                    VoiceRoomConfig {
                        stream_id,
                        stream_type: 0,
                        mode: 1,
                        perm: 0,
                        vad: 1,
                    },
                ) {
                    Ok(()) | Err(VoiceError::RoomExists) => {}
                    Err(_) => return Err(IdentityError::Protocol),
                }
                self.voice
                    .handle_client_join(room_id, guid, payload, None)
                    .map_err(|_| IdentityError::Protocol)?
                    .ok_or(IdentityError::Protocol)?
                    .outbound
            }
            messages::S_SYNC_CCMINI_VOICE_TYPE => {
                let voice_type =
                    messages::decode_voice_type(payload).map_err(|_| IdentityError::Protocol)?;
                self.voice
                    .set_voice_type(room_id, guid, voice_type)
                    .map_err(|_| IdentityError::Protocol)?
            }
            _ => return Ok(None),
        };
        self.relay_outbound(guid, outbound).map(Some)
    }

    // ---------------------------------------------------------------------
    // Admin-backed client features (shop, activities, notices, reports,
    // room invitations). Every path stays inert when the admin database was
    // not supplied, so the existing protocol tests keep their behaviour.
    // ---------------------------------------------------------------------

    fn client_service_message(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Option<Vec<ClearFrame>>, IdentityError> {
        if self.client.is_none() {
            return Ok(None);
        }
        let frames = match message_id {
            5021 => self.client_shop_buy(game, payload, false)?,
            5023 => self.client_shop_buy(game, payload, true)?,
            5100 | 5105 => self.client_activity_op(game, message_id, payload)?,
            1998 => self.client_report(game, payload)?,
            5200 => self.client_report_screenshot(game, payload)?,
            1721..=1724 => self.client_mail(game, message_id, payload)?,
            1807 => self.client_chat_room_invite(game, payload)?,
            4836 => self.client_room_invite(game, payload, false)?,
            4846 => self.client_room_invite(game, payload, true)?,
            4840 => self.client_room_invite_feedback(game, payload)?,
            _ => return Ok(None),
        };
        Ok(Some(frames))
    }

    fn client_shop_sync_frame(&self, player: PlayerId) -> Result<Option<Vec<u8>>, IdentityError> {
        let Some(client) = self.client.as_ref() else {
            return Ok(None);
        };
        let now = unix_millis()? as i64 / 1_000;
        if client
            .shop_entries()
            .map_err(|_| IdentityError::Protocol)?
            .is_empty()
        {
            // No product configured yet: keep the recovered original rotation
            // instead of replacing it with an empty panel.
            return Ok(None);
        }
        let layout = client
            .shop_layout(now)
            .map_err(|_| IdentityError::Protocol)?;
        let bought = client
            .today_bought_shop_items(player.get(), now)
            .map_err(|_| IdentityError::Protocol)?;
        let (date, week) = crate::client_notice::shop_calendar_strings(now);
        Ok(Some(
            crate::economy_messages::encode_shop_sync(
                &date,
                &week,
                0,
                &bought,
                &layout.daily,
                &layout.featured,
                &layout.featured_price,
                &layout.limited,
                &layout.limited_price,
                &layout.limited_count_time,
                &layout.limited_count_time,
                &layout.limited_name_desc,
            )
            .map_err(|_| IdentityError::Protocol)?,
        ))
    }

    /// Mailbox + lobby bulletin frames for one player at login.
    fn client_notice_frames(&mut self, player: PlayerId) -> Result<Vec<Vec<u8>>, IdentityError> {
        let Some(client) = self.client.as_ref() else {
            return Ok(Vec::new());
        };
        let now = unix_millis()? as i64 / 1_000;
        client
            .ensure_mails(player.get(), now)
            .map_err(|_| IdentityError::Protocol)?;
        let mails = client
            .mails(player.get())
            .map_err(|_| IdentityError::Protocol)?;
        let mut frames = Vec::new();
        if !mails.is_empty() {
            frames.push(
                crate::client_notice::encode_formal_mail_list(&mails)
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        for notice in client
            .published_notices()
            .map_err(|_| IdentityError::Protocol)?
        {
            if !matches!(notice.kind.as_str(), "marquee" | "emergency") {
                continue;
            }
            let timeout = if notice.kind == "emergency" {
                3_600
            } else {
                7 * 86_400
            };
            let interval = if notice.kind == "emergency" { 60 } else { 300 };
            let content = serde_json::json!({
                "notice_id": notice.id,
                "start_time_epoch_sec": notice.published_at,
                "timeout": timeout,
                "interval": interval,
                // `c_add_announce` lands in `bulletin_message_panel.nxs`,
                // whose `show_msg` calls `set_richtext`, so the bulletin uses
                // the same native rich label as the mail body (single line).
                "content": crate::announcement_rich::markdown_to_marquee(&notice.body).markup,
            });
            frames.push(
                crate::client_notice::encode_add_announce(&content.to_string())
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        Ok(frames)
    }

    /// Credit a reward payload. Unknown catalog ids are reported and skipped;
    /// currency always lands on the real account row.
    fn client_grant_rewards(
        &mut self,
        player: PlayerId,
        rewards: &crate::client_notice::Rewards,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let mut granted = Vec::new();
        for (type_id, _) in &rewards.items {
            match self
                .catalog
                .items()
                .iter()
                .copied()
                .find(|item| item.type_id == *type_id)
            {
                Some(item) => {
                    self.store
                        .purchase_item(
                            player,
                            item,
                            &self.catalog,
                            crate::economy::Currency::StarCoins,
                            0,
                        )
                        .map_err(IdentityError::Store)?;
                    granted.push(*type_id);
                }
                None => eprintln!("reward item {type_id} is not in the catalog"),
            }
        }
        let mut frames = Vec::new();
        if !granted.is_empty() {
            let records = self
                .store
                .inventory_records(player, &self.catalog)
                .map_err(IdentityError::Store)?;
            for page in [4, 7, 13, 20, 21] {
                let items: Vec<_> = records
                    .iter()
                    .filter(|(item_page, record)| {
                        *item_page == page && granted.contains(&record.type_id)
                    })
                    .map(|(_, record)| *record)
                    .collect();
                if !items.is_empty() {
                    frames.push(
                        crate::economy_messages::encode_inventory_add(page, &items)
                            .map_err(|_| IdentityError::Protocol)?,
                    );
                }
            }
        }
        for (currency, amount) in [
            (crate::economy::Currency::StarCoins, rewards.star_coins),
            (crate::economy::Currency::RawStones, rewards.raw_stones),
        ] {
            if amount == 0 {
                continue;
            }
            let mut account = self
                .store
                .currency_account(player, currency)
                .map_err(IdentityError::Store)?;
            account.balance = account.balance.saturating_add(amount);
            self.store
                .set_currency_account(player, currency, account)
                .map_err(IdentityError::Store)?;
        }
        if rewards.star_coins > 0 || rewards.raw_stones > 0 {
            let cash = self
                .store
                .currency_account(player, crate::economy::Currency::StarCoins)
                .map_err(IdentityError::Store)?
                .wire_balance()
                .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
            let gem = self
                .store
                .currency_account(player, crate::economy::Currency::RawStones)
                .map_err(IdentityError::Store)?
                .wire_balance()
                .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
            frames.push(
                crate::economy_messages::encode_cash_sync(cash, gem, 0, 0)
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        Ok(frames)
    }

    fn client_activity_reward_frames(
        &self,
        player: PlayerId,
        rewards: &crate::client_notice::Rewards,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let mut frames = Vec::new();
        if !rewards.items.is_empty() {
            let records = self
                .store
                .inventory_records(player, &self.catalog)
                .map_err(IdentityError::Store)?;
            let mut pages: BTreeMap<u32, Vec<_>> = BTreeMap::new();
            for (page, item) in records {
                if rewards.items.contains_key(&item.type_id) {
                    pages.entry(page).or_default().push(item);
                }
            }
            for (page, items) in pages {
                frames.push(
                    crate::economy_messages::encode_inventory_add(page, &items)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
            if self.catalog.items().iter().any(|item| {
                item.kind == crate::catalog::ItemKind::Module
                    && rewards.items.contains_key(&item.type_id)
            }) {
                let inventory = self
                    .store
                    .account_inventory(player)
                    .map_err(IdentityError::Store)?;
                let blocks = crate::players::module_catalog_ids(&inventory, &self.catalog);
                frames.push(
                    crate::economy_messages::encode_block_unlock_sync(&blocks)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
        }
        if rewards.star_coins > 0 || rewards.raw_stones > 0 {
            let cash = self
                .store
                .currency_account(player, crate::economy::Currency::StarCoins)
                .map_err(IdentityError::Store)?
                .wire_balance()
                .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
            let gem = self
                .store
                .currency_account(player, crate::economy::Currency::RawStones)
                .map_err(IdentityError::Store)?
                .wire_balance()
                .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
            frames.push(
                crate::economy_messages::encode_cash_sync(cash, gem, 0, 0)
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        Ok(frames)
    }

    /// Auto-grant completed activity rewards.
    fn client_activity_event(
        &mut self,
        player: PlayerId,
        event: &str,
        amount: u64,
        mode: Option<u16>,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let now = unix_millis()? as i64 / 1_000;
        let touched = {
            let Some(client) = self.client.as_ref() else {
                return Ok(Vec::new());
            };
            client
                .record_event(player.get(), event, amount, mode, now)
                .map_err(|error| {
                    eprintln!("activity event {event} failed: {error}");
                    IdentityError::Protocol
                })?
        };
        let mut frames = Vec::new();
        for activity in touched {
            if !activity.complete() || activity.claimed {
                continue;
            }
            let (_, rewards) = {
                let Some(client) = self.client.as_ref() else {
                    break;
                };
                client
                    .claim(player.get(), activity.id, now, &self.catalog)
                    .map_err(|error| {
                        eprintln!("activity reward failed: {error}");
                        IdentityError::Protocol
                    })?
            };
            frames.extend(self.client_activity_reward_frames(player, &rewards)?);
        }
        Ok(frames)
    }

    fn client_shop_buy(
        &mut self,
        game: &GameSession,
        payload: &[u8],
        block: bool,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(client) = self.client.as_ref() else {
            return Ok(Vec::new());
        };
        let mut input = Reader::new(payload);
        let (shop_type, type_ids) = if block {
            input.string()?; // block_theme_type
            let block_type = input.u32()?;
            input.u32()?; // currency_buy_type
            input.u32()?; // currency_buy_index
            // SHOP_TYPE_DAILY is 2; the module shop has no group of its own.
            (2u8, vec![block_type])
        } else {
            input.string()?; // date_str
            input.string()?; // weekly_str
            let shop_type = input.u8()?;
            let item_count = input.count()?;
            if item_count == 0 || item_count > 16 {
                let error = crate::client_notice::ClientError::UnknownItem;
                return Ok(vec![
                    encoded_response(crate::client_notice::encode_buy_result(
                        0,
                        0,
                        error.buy_result_code(),
                    )),
                    encoded_response(
                        crate::client_notice::encode_shop_failure_tip(&error)
                            .map_err(|_| IdentityError::Protocol)?,
                    ),
                ]);
            }
            let mut type_ids = Vec::with_capacity(item_count);
            for _ in 0..item_count {
                type_ids.push(input.u32()?);
            }
            input.u64()?; // client price quote
            input.u64()?; // coupon_guid
            (shop_type, type_ids)
        };
        input.finish()?;
        let bought = match client.purchase_shop_items_with_grants(
            game.player.get() as i64,
            &type_ids,
            &self.catalog,
            (!block).then_some(shop_type),
        ) {
            Ok(bought) => bought,
            Err((type_id, error)) => {
                return Ok(vec![
                    encoded_response(crate::client_notice::encode_buy_result(
                        type_id,
                        1,
                        error.buy_result_code(),
                    )),
                    encoded_response(
                        crate::client_notice::encode_shop_failure_tip(&error)
                            .map_err(|_| IdentityError::Protocol)?,
                    ),
                ]);
            }
        };
        let mut frames = vec![
            crate::economy_messages::encode_shop_buy_success(shop_type, &bought.requested_type_ids)
                .map_err(|_| IdentityError::Protocol)?,
        ];
        if block && let Some(type_id) = bought.requested_type_ids.first() {
            frames.push(crate::economy_messages::encode_block_buy_success(*type_id));
        }
        let item_types: BTreeSet<u32> = bought.granted_type_ids.iter().copied().collect();
        if !item_types.is_empty() {
            let records = self
                .store
                .inventory_records(game.player, &self.catalog)
                .map_err(IdentityError::Store)?;
            let mut pages: BTreeMap<u32, Vec<_>> = BTreeMap::new();
            for (page, item) in records {
                if item_types.contains(&item.type_id) {
                    pages.entry(page).or_default().push(item);
                }
            }
            for (page, items) in pages {
                frames.push(
                    crate::economy_messages::encode_inventory_add(page, &items)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
            if item_types.iter().any(|type_id| {
                self.catalog
                    .contains(crate::catalog::ItemKind::Module, *type_id)
            }) {
                let inventory = self
                    .store
                    .account_inventory(game.player)
                    .map_err(IdentityError::Store)?;
                let blocks = crate::players::module_catalog_ids(&inventory, &self.catalog);
                frames.push(
                    crate::economy_messages::encode_block_unlock_sync(&blocks)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
        }
        if let Some(sync) = self.client_shop_sync_frame(game.player)? {
            frames.push(sync);
        }
        let cash = self
            .store
            .currency_account(game.player, crate::economy::Currency::StarCoins)
            .map_err(IdentityError::Store)?
            .wire_balance()
            .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
        let gem = self
            .store
            .currency_account(game.player, crate::economy::Currency::RawStones)
            .map_err(IdentityError::Store)?
            .wire_balance()
            .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
        frames.push(
            crate::economy_messages::encode_cash_sync(cash, gem, 0, 0)
                .map_err(|_| IdentityError::Protocol)?,
        );
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    fn client_gift_shop_op(
        &mut self,
        player: PlayerId,
        acti_id: u32,
        op_name: &str,
        args: &[u64],
        now: i64,
    ) -> Result<Option<Vec<ClearFrame>>, IdentityError> {
        let request = match GiftShopRequest::parse(op_name, args) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(None),
            Err(error) => {
                let code = Self::gift_shop_error_code(&error);
                let gift_id = args
                    .first()
                    .and_then(|value| u32::try_from(*value).ok())
                    .unwrap_or(0);
                let count = args
                    .get(1)
                    .and_then(|value| u32::try_from(*value).ok())
                    .unwrap_or(0);
                return Ok(Some(vec![encoded_response(
                    crate::client_notice::encode_buy_result(gift_id, count, code),
                )]));
            }
        };
        let gift_id = request.gift_id;
        let requested_count = request.count;
        let purchase =
            match self
                .shop_gifts
                .purchase(&mut self.store, player, &self.catalog, &request, now)
            {
                Ok(purchase) => purchase,
                Err(error) => {
                    if matches!(error, GiftShopError::Store(_)) {
                        eprintln!("gift shop purchase failed: {error}");
                    }
                    return Ok(Some(vec![encoded_response(
                        crate::client_notice::encode_buy_result(
                            gift_id,
                            requested_count,
                            Self::gift_shop_error_code(&error),
                        ),
                    )]));
                }
            };
        let mut frames = vec![
            crate::client_notice::encode_activity_op(acti_id, op_name, args)
                .map_err(|_| IdentityError::Protocol)?,
            crate::client_notice::encode_shop_gift_buy_result(
                purchase.gift_id,
                purchase.purchased_after,
                purchase.client_buy_time,
                &purchase.selected_ids,
                &purchase.reward_ids,
            )
            .map_err(|_| IdentityError::Protocol)?,
        ];
        let item_types: BTreeSet<u32> = purchase
            .items
            .iter()
            .map(|(item, _)| item.type_id)
            .collect();
        if !item_types.is_empty() {
            let records = self
                .store
                .inventory_records(player, &self.catalog)
                .map_err(IdentityError::Store)?;
            let mut pages: BTreeMap<u32, Vec<_>> = BTreeMap::new();
            for (page, item) in records {
                if item_types.contains(&item.type_id) {
                    pages.entry(page).or_default().push(item);
                }
            }
            for (page, items) in pages {
                frames.push(
                    crate::economy_messages::encode_inventory_add(page, &items)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
            if purchase
                .items
                .iter()
                .any(|(item, _)| item.kind == crate::catalog::ItemKind::Module)
            {
                let inventory = self
                    .store
                    .account_inventory(player)
                    .map_err(IdentityError::Store)?;
                let blocks = crate::players::module_catalog_ids(&inventory, &self.catalog);
                frames.push(
                    crate::economy_messages::encode_block_unlock_sync(&blocks)
                        .map_err(|_| IdentityError::Protocol)?,
                );
            }
        }
        let cash = self
            .store
            .currency_account(player, crate::economy::Currency::StarCoins)
            .map_err(IdentityError::Store)?
            .wire_balance()
            .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
        let gem = self
            .store
            .currency_account(player, crate::economy::Currency::RawStones)
            .map_err(IdentityError::Store)?
            .wire_balance()
            .map_err(|_| IdentityError::Store(PlayerStoreError::InvalidBalance))?;
        frames.push(
            crate::economy_messages::encode_cash_sync(cash, gem, 0, 0)
                .map_err(|_| IdentityError::Protocol)?,
        );
        Ok(Some(frames.into_iter().map(encoded_response).collect()))
    }

    fn gift_shop_error_code(error: &GiftShopError) -> u8 {
        match error {
            GiftShopError::InsufficientFunds => crate::client_notice::BUY_RESULT_INSUFFICIENT_FUNDS,
            GiftShopError::LimitReached => crate::client_notice::BUY_RESULT_LIMIT_REACHED,
            GiftShopError::UnsupportedCurrency => {
                crate::client_notice::BUY_RESULT_UNSUPPORTED_CURRENCY
            }
            GiftShopError::UnsupportedGiftType | GiftShopError::WrongOperation => {
                crate::client_notice::BUY_RESULT_UNSUPPORTED_GIFT
            }
            GiftShopError::InvalidSelection | GiftShopError::InvalidQuantity => {
                crate::client_notice::BUY_RESULT_INVALID_SELECTION
            }
            GiftShopError::Store(_) | GiftShopError::Random => {
                crate::client_notice::BUY_RESULT_GIFT_STORAGE
            }
            GiftShopError::UnknownGift | GiftShopError::InvalidBuyType => {
                crate::client_notice::BUY_RESULT_UNKNOWN_ITEM
            }
        }
    }

    fn client_activity_op(
        &mut self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        self.client_activity_op_for_player(game.player, message_id, payload)
    }

    /// Test and diagnostic entry for one complete 5100/5105 frame body.
    pub fn handle_activity_op_frame(
        &mut self,
        player: PlayerId,
        frame: &ClearFrame,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let (message_id, used) =
            wire::decode_message_id(&frame.body).ok_or(IdentityError::Protocol)?;
        if !matches!(message_id, 5100 | 5105) {
            return Err(IdentityError::Protocol);
        }
        self.client_activity_op_for_player(player, message_id, &frame.body[used..])
    }

    fn client_activity_op_for_player(
        &mut self,
        player: PlayerId,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let acti_id = input.u32()?;
        let op_name = String::from_utf8_lossy(&input.string()?).into_owned();
        let argc = input.count()?;
        if argc > 32 {
            return Err(IdentityError::Protocol);
        }
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            args.push(input.u64()?);
        }
        if message_id == 5105 {
            input.string()?; // op_json
        }
        input.finish()?;
        let now = unix_millis()? as i64 / 1_000;
        if message_id == 5100
            && let Some(frames) = self.client_gift_shop_op(player, acti_id, &op_name, &args, now)?
        {
            return Ok(frames);
        }
        let activity_now = {
            let Some(client) = self.client.as_ref() else {
                return Ok(Vec::new());
            };
            let by_admin_id = client
                .activity(player.get(), i64::from(acti_id))
                .map_err(|_| IdentityError::Protocol)?;
            match by_admin_id {
                Some(activity) => Some(activity),
                None => client
                    .activities(player.get())
                    .map_err(|_| IdentityError::Protocol)?
                    .into_iter()
                    .find(|activity| activity.client_acti_id == Some(acti_id)),
            }
        };
        let Some(mut activity) = activity_now else {
            // Not an activity this server configured: answer nothing rather
            // than invent progress for a client template.
            return Ok(Vec::new());
        };
        let claim_name = matches!(
            op_name.to_ascii_lowercase().as_str(),
            "claim" | "get_reward" | "getreward" | "receive" | "reward" | "领取"
        );
        let mut frames = Vec::new();
        let mut granted = false;
        if claim_name && activity.complete() && !activity.claimed {
            let (claimed, rewards) = {
                let Some(client) = self.client.as_ref() else {
                    return Ok(Vec::new());
                };
                client
                    .claim(player.get(), activity.id, now, &self.catalog)
                    .map_err(|error| {
                        eprintln!("activity reward failed: {error}");
                        IdentityError::Protocol
                    })?
            };
            frames.extend(self.client_activity_reward_frames(player, &rewards)?);
            activity = claimed;
            granted = true;
        }
        if let Some(client_acti_id) = activity.client_acti_id {
            let start_time = activity.starts_at.unwrap_or(now).max(0) as u64;
            let end_time = activity.ends_at.unwrap_or(now + 7 * 86_400).max(0) as u64;
            let reddot = u8::from(activity.complete() && !activity.claimed);
            frames.push(
                crate::client_notice::encode_activity_data(
                    client_acti_id,
                    crate::client_notice::ActivityCommon {
                        reddot,
                        open_status: 1,
                        start_time,
                        end_time,
                        open_type: 0,
                        daily_valid_status: 1,
                    },
                    &[
                        activity.progress.min(i32::MAX as u64) as i32,
                        activity.target.min(i32::MAX as u64) as i32,
                        i32::from(activity.claimed),
                    ],
                )
                .map_err(|_| IdentityError::Protocol)?,
            );
        }
        let ack_args: Vec<u64> = if args.is_empty() {
            vec![u64::from(granted)]
        } else {
            args
        };
        frames.push(
            crate::client_notice::encode_activity_op(acti_id, &op_name, &ack_args)
                .map_err(|_| IdentityError::Protocol)?,
        );
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    fn client_report(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(client) = self.client.as_ref() else {
            return Ok(Vec::new());
        };
        let mut input = Reader::new(payload);
        let target = input.u64()?;
        let tag = String::from_utf8_lossy(&input.string()?).into_owned();
        let reason = String::from_utf8_lossy(&input.string()?).into_owned();
        let cheat_count = input.count()?;
        if cheat_count > 16 {
            return Err(IdentityError::Protocol);
        }
        let mut cheat = Vec::with_capacity(cheat_count);
        for _ in 0..cheat_count {
            cheat.push(String::from_utf8_lossy(&input.string()?).into_owned());
        }
        let other_reason = String::from_utf8_lossy(&input.string()?).into_owned();
        let extra_args = String::from_utf8_lossy(&input.string()?).into_owned();
        let origin = String::from_utf8_lossy(&input.string()?).into_owned();
        input.finish()?;
        let reject = |value: bool| {
            Ok(vec![encoded_response(
                crate::client_notice::encode_upload_screenshot_report(value, "", 0)
                    .expect("fixed empty screenshot path encodes"),
            )])
        };
        let reporter = game.player.get();
        if target == 0 || target == reporter as u64 {
            return reject(false);
        }
        if !client
            .report_player_exists(target as i64)
            .map_err(|_| IdentityError::Protocol)?
        {
            return reject(false);
        }
        let content = [reason.trim(), other_reason.trim(), &cheat.join(" / ")]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if content.is_empty() {
            return reject(false);
        }
        let category = if tag.trim().is_empty() {
            "player"
        } else {
            tag.trim()
        };
        let evidence = serde_json::json!({
            "cheat_reason": cheat,
            "other_reason": other_reason,
            "extra_args": extra_args,
            "origin": origin,
            "screenshot": null,
        });
        let now = unix_millis()? as i64 / 1_000;
        let report_id =
            match client.create_report(target as i64, reporter, category, &content, &evidence, now)
            {
                Ok(report_id) => report_id,
                Err(error) => {
                    eprintln!("report rejected: {error:?}");
                    return reject(false);
                }
            };
        // No screenshot is requested; the real id lets the backend correlate
        // the accepted report with its stored row.
        Ok(vec![encoded_response(
            crate::client_notice::encode_upload_screenshot_report(false, "", report_id as u64)
                .map_err(|_| IdentityError::Protocol)?,
        )])
    }

    fn client_report_screenshot(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(client) = self.client.as_ref() else {
            return Ok(Vec::new());
        };
        let mut input = Reader::new(payload);
        let report_id = input.u64()?;
        let url = String::from_utf8_lossy(&input.string()?).into_owned();
        input.finish()?;
        if report_id == 0 || url.trim().is_empty() {
            return Err(IdentityError::Protocol);
        }
        let now = unix_millis()? as i64 / 1_000;
        client
            .attach_screenshot(report_id as i64, game.player.get(), url.trim(), now)
            .map_err(|_| IdentityError::Protocol)?;
        Ok(Vec::new())
    }

    fn client_mail(
        &mut self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if self.client.is_none() {
            return Ok(Vec::new());
        }
        let player = game.player.get();
        let mut frames = Vec::new();
        match message_id {
            1721 => {
                let mail_id = Reader::new(payload).u32()?;
                let client = self.client.as_ref().expect("checked above");
                client
                    .mark_mail_read(player, mail_id)
                    .map_err(|_| IdentityError::Protocol)?;
            }
            1722 => {
                let mail_id = Reader::new(payload).u32()?;
                let extract = {
                    let client = self.client.as_ref().expect("checked above");
                    client.begin_extract(player, mail_id).ok()
                };
                match extract {
                    Some(extract) => {
                        frames.extend(self.client_grant_rewards(game.player, &extract.rewards)?);
                        frames.push(crate::client_notice::encode_formal_mail_extract(mail_id));
                    }
                    None => {
                        let client = self.client.as_ref().expect("checked above");
                        let mails = client.mails(player).map_err(|_| IdentityError::Protocol)?;
                        frames.push(
                            crate::client_notice::encode_formal_mail_list(&mails)
                                .map_err(|_| IdentityError::Protocol)?,
                        );
                    }
                }
            }
            1723 => {
                let mail_id = Reader::new(payload).u32()?;
                let client = self.client.as_ref().expect("checked above");
                if client
                    .delete_mail(player, mail_id)
                    .map_err(|_| IdentityError::Protocol)?
                {
                    frames.push(crate::client_notice::encode_formal_mail_del(mail_id));
                }
            }
            1724 => {
                if !payload.is_empty() {
                    return Err(IdentityError::Protocol);
                }
                let pending: Vec<_> = {
                    let client = self.client.as_ref().expect("checked above");
                    client
                        .mails(player)
                        .map_err(|_| IdentityError::Protocol)?
                        .into_iter()
                        .filter(|mail| !mail.is_extracted)
                        .collect()
                };
                let mut extracted = Vec::new();
                for mail in pending {
                    let extract = {
                        let client = self.client.as_ref().expect("checked above");
                        client.begin_extract(player, mail.mail_id).ok()
                    };
                    if let Some(extract) = extract {
                        frames.extend(self.client_grant_rewards(game.player, &extract.rewards)?);
                        extracted.push(mail.mail_id);
                    }
                }
                if !extracted.is_empty() {
                    frames.push(
                        crate::client_notice::encode_formal_mail_extract_all(&extracted)
                            .map_err(|_| IdentityError::Protocol)?,
                    );
                }
            }
            _ => {}
        }
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    fn client_chat_room_invite(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::social_messages as messages;
        let request =
            messages::decode_room_invite_chat(payload).map_err(|_| IdentityError::Protocol)?;
        if request.channel != crate::social_messages::CHANNEL_CURRENT {
            return Err(IdentityError::Protocol);
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(1807),
            )]);
        };
        let Some(room) = lobby
            .room_lookup(request.room_id)
            .map_err(IdentityError::Store)?
        else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(1807),
            )]);
        };
        let guid = game.player.get() as u64;
        let now = unix_millis()?;
        let invite = match self.social.as_mut() {
            Some(social) => Some(social.post_room_invite(
                guid,
                request.language,
                request.msg_type,
                &request.msg,
                &request.extra_msg,
                room.id,
                u32::from(room.match_type),
                now,
            )),
            None => None,
        };
        let outbound = match invite {
            Some(Ok(outbound)) => outbound,
            Some(Err(crate::social::SocialError::Muted(seconds))) => {
                let mut frames = vec![encoded_response(penalty_gate::gm_sync_frame(
                    penalty_gate::now_seconds(),
                    seconds,
                ))];
                frames.push(encoded_response(
                    crate::capture_spectator::encode_room_operation_failure(1807),
                ));
                return Ok(frames);
            }
            Some(Err(error)) => return Err(IdentityError::Social(error)),
            None => Vec::new(),
        };
        if let Some(client) = self.client.as_ref() {
            let name = self
                .store
                .load(game.player)
                .map(|player| player.name)
                .unwrap_or_default();
            let _ = client.record_chat_invite(
                guid,
                &name,
                room.id,
                u64::from(room.match_type),
                now as i64 / 1_000,
            );
        }
        self.relay_outbound(guid, outbound)
    }

    fn client_room_invite(
        &mut self,
        game: &GameSession,
        payload: &[u8],
        editor: bool,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let target = input.u64()?;
        let seat = if editor { 0 } else { input.u64()? };
        input.finish()?;
        let failure = |id: u64| {
            vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(id),
            )]
        };
        let guid = game.player.get() as u64;
        if target == 0 || target == guid {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        };
        let Some(room_id) = lobby
            .member_room(game.player)
            .map_err(IdentityError::Store)?
        else {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        };
        let Some(room) = lobby.room_lookup(room_id).map_err(IdentityError::Store)? else {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        };
        let snapshot = lobby.snapshot(room_id).map_err(IdentityError::Store)?;
        let players = snapshot.as_ref().map_or(0, |snap| snap.members.len()) as u64;
        let capacity = room.capacity.map_or(0, |cap| cap as u64);
        if crate::players::PlayerId::from_i64(target as i64) == game.player
            || self
                .store
                .load(crate::players::PlayerId::from_i64(target as i64))
                .is_err()
        {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        }
        let Some(ticket) = self
            .game_sessions
            .iter()
            .find(|(_, session)| {
                session.as_ref().is_some_and(|session| {
                    session.player.get() as u64 == target && session.outbox.is_some()
                })
            })
            .map(|(ticket, _)| *ticket)
        else {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        };
        let Some(client) = self.client.as_ref() else {
            return Ok(failure(if editor { 4846 } else { 4836 }));
        };
        let inviter_name = self
            .store
            .load(game.player)
            .map(|player| player.name)
            .unwrap_or_default();
        let now = unix_millis()? as i64 / 1_000;
        let session = client
            .create_invite(
                guid,
                &inviter_name,
                target,
                room.id,
                seat,
                u64::from(room.match_type),
                now,
            )
            .map_err(|_| IdentityError::Protocol)?;
        let body = if editor {
            crate::client_notice::encode_editor_room_invite_player(
                room.scene_id,
                session,
                guid,
                u8::try_from(players).unwrap_or(u8::MAX),
                room.match_type,
            )
        } else {
            crate::client_notice::encode_room_invite_player(
                session,
                guid,
                room.id,
                seat,
                u64::from(room.match_type),
                players,
                capacity,
            )
        };
        self.deliver(ticket, vec![body])?;
        Ok(Vec::new())
    }

    fn client_room_invite_feedback(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let session = input.u64()?;
        let accept = input.u8()?;
        input.finish()?;
        let guid = game.player.get() as u64;
        let now = unix_millis()? as i64 / 1_000;
        let failure = || {
            vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(4840),
            )]
        };
        let invite = {
            let Some(client) = self.client.as_ref() else {
                return Ok(failure());
            };
            client
                .pending_invite(session, guid, now)
                .map_err(|_| IdentityError::Protocol)?
        };
        let Some(invite) = invite else {
            return Ok(failure());
        };
        if accept == 0 {
            if let Some(client) = self.client.as_ref() {
                client
                    .set_invite_status(session, "declined", now)
                    .map_err(|_| IdentityError::Protocol)?;
            }
            let inviter_ticket = self
                .game_sessions
                .iter()
                .find(|(_, other)| {
                    other.as_ref().is_some_and(|other| {
                        other.player.get() as u64 == invite.inviter && other.outbox.is_some()
                    })
                })
                .map(|(ticket, _)| *ticket);
            if let Some(ticket) = inviter_ticket {
                self.deliver(
                    ticket,
                    vec![crate::client_notice::encode_room_invite_refuse(guid, 0)],
                )?;
            }
            return Ok(Vec::new());
        }
        // Accepting reuses the real Game4831 join path so the client enters the
        // same room through its native join-success frame.
        let mut join = Vec::new();
        join.extend(crate::fields::encode_u64(invite.room_id));
        join.extend(crate::fields::encode_u64(invite.seat));
        join.push(0);
        let frames = match self.game_join_room(game, &join) {
            Ok(frames) => frames,
            Err(_) => return Ok(failure()),
        };
        let joined = frames.iter().any(|frame| {
            crate::wire::decode_message_id(&frame.body).is_some_and(|(id, _)| id == 1430)
        });
        if let Some(client) = self.client.as_ref() {
            client
                .set_invite_status(session, if joined { "accepted" } else { "expired" }, now)
                .map_err(|_| IdentityError::Protocol)?;
        }
        Ok(frames)
    }

    fn process_game_frame(
        &mut self,
        game: &mut GameSession,
        frame: &ClearFrame,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        self.revalidate_enabled(game)?;
        // Game16 is a transport heartbeat and may arrive with a saved frame
        // cursor after a reconnect. It never consumes or advances the client
        // save window, so accept its sequence instead of dropping the session.
        if message_id == 16 {
            if !payload.is_empty() {
                return Err(IdentityError::Protocol);
            }
            return self.game_heartbeat(game);
        }
        if matches!(message_id, 14 | 1020) {
            if frame.sequence != 0 {
                return Err(IdentityError::Protocol);
            }
            return match message_id {
                14 => Self::game_confirm(game, payload),
                1020 => Self::game_ntp(game, payload),
                _ => unreachable!(),
            };
        }
        let pk_paused = game.arena.and_then(|id| self.rooms.get(id))
            .and_then(|room| room.pk_1201_round.as_ref())
            .is_some_and(|round| !round.damage_allowed());
        if pk_paused && matches!(message_id,
            1026 | 1027 | 1033 | 1035..=1039 | 1041 | 1042 | 1044 |
            3020..=3053 | 4670 | 4672 | 5000 | 5041 | 5668)
        {
            if frame.sequence == 0 {
                return Ok(Vec::new());
            }
            if frame.sequence <= game.last_client_sequence {
                return Ok(vec![response(52, fields::encode_i32(game.last_client_sequence as i32))?]);
            }
            game.last_client_sequence = frame.sequence;
            if game.last_client_sequence - game.last_client_confirmed >= 10 {
                game.last_client_confirmed = game.last_client_sequence;
                return Ok(vec![response(52, fields::encode_i32(game.last_client_sequence as i32))?]);
            }
            return Ok(Vec::new());
        }
        if message_id == 4890 {
            if frame.sequence != 0 {
                return Err(IdentityError::Protocol);
            }
            return self.game_other_garage(game, payload);
        }
        // Admin-backed client requests are accepted both inside and outside
        // the saved window: the native IDL marks some of them `save:false`.
        let moments_request = matches!(message_id, 2520..=2536);
        if self.client.is_some() || moments_request {
            if frame.sequence != 0 && frame.sequence <= game.last_client_sequence {
                return Ok(vec![response(
                    52,
                    fields::encode_i32(game.last_client_sequence as i32),
                )?]);
            }
            let handled = if moments_request {
                self.game_moments_message(game, message_id, payload)?
            } else {
                self.client_service_message(game, message_id, payload)?
            };
            if let Some(mut output) = handled {
                Self::save_game_output(game, &mut output, self.native_physics_qa)?;
                if frame.sequence != 0 {
                    game.last_client_sequence = frame.sequence;
                    if game.last_client_sequence - game.last_client_confirmed >= 10 {
                        output.push(response(
                            52,
                            fields::encode_i32(game.last_client_sequence as i32),
                        )?);
                        game.last_client_confirmed = game.last_client_sequence;
                    }
                }
                return Ok(output);
            }
        }
        // Client physics/state/input frames are sent outside the save window:
        // they carry sequence zero and never move the saved reply cursor.
        if matches!(message_id, 5131 | 1024 | 1025 | 1028) {
            if frame.sequence != 0 {
                return Err(IdentityError::Protocol);
            }
            let mut output = self.gameplay_message(game, message_id, payload)?;
            let live_stage_member = game.arena
                .and_then(|room_id| self.rooms.get(room_id))
                .and_then(|room| room.members.get(&game.ticket))
                .is_some_and(|member| member.entered && !member.dismantled
                    && member.participation == crate::arena::Participation::Combat);
            if game.trial.is_some() && live_stage_member {
                output.extend(self.game_trial_message(game, message_id, payload)?);
            }
            if message_id == crate::client_gameplay::MSG_SYNC_CLIENT_PHYSICS
                && live_stage_member && !game.leaving_arena
                && game.trial.as_ref().is_some_and(|trial| matches!(trial.stage(), crate::trial::DELETE_STAGE_ID | crate::trial::LEAP_STAGE_ID))
            {
                output.extend(self.advance_course(game)?);
            }
            if message_id == crate::client_gameplay::MSG_SYNC_CLIENT_PHYSICS
                && live_stage_member && !game.leaving_arena
                && game.trial.as_ref().is_some_and(|trial| trial.stage() == crate::trial::BUILDER_STAGE_ID)
            {
                output.extend(self.advance_builder_stage(game)?);
            }
            if game.trial.is_some() {
                Self::save_game_output(game, &mut output, self.native_physics_qa)?;
            }
            return Ok(output);
        }
        if frame.sequence == 0 {
            // The native protocol marks some requests `save:false`, so they
            // arrive outside the saved window with sequence zero: skill/force
            // telemetry (3040/3041), missiles (3030/3031), turret hits (3049) and ice wall
            // placement (3053). They still carry gameplay.
            let mut output = match message_id {
                1000 => self.game_gm_order(game, payload)?,
                3040 | 3041 => self.game_arena_combat_with_melee_stage(game, message_id, payload)?,
                2002 => self.game_private_lobby_op(game, payload)?,
                3030 => self.game_missile_fire(game, payload)?,
                3031 => self.game_missile_move(game, payload)?,
                3049 => self.game_auto_gun_hit(game, payload)?,
                3042 => self.game_teleport_request(game, payload)?,
                3050 => self.game_hit_circuit_block(game, payload)?,
                3045 => self.game_place_tank_projection(game, payload)?,
                3053 => self.game_place_ice_wall(game, payload)?,
                4635 => self.game_stage_restart(game, payload)?,
                4660 | 4661 => Self::game_stage_cinema(game, message_id, payload)?,
                5000 => self.game_build_block(game, payload)?,
                5041 => self.game_bomb_self(game, payload)?,
                5668 => self.game_restore_vehicle_copy(game, payload)?,
                1041 => self.game_gravity_gun_shoot(game, payload)?,
                1042 => self.game_balloon_size(game, payload)?,
                5125 => self.game_perform_trumpet(game, payload)?,
                1038 => self.game_skill_keep_alive(game, payload)?,
                1044 => self.game_ejection_core_state(game, payload)?,
                3035 => self.game_aim_threat(game, payload)?,
                3047 | 3048 => self.game_relay_skill_entity(game, message_id, payload)?,
                _ => {
                    // Native clients send zero-sequence control ids that this
                    // private server does not implement yet (for example 3043
                    // during an arena match). Dropping the TCP session for one
                    // such frame made the client reconnect and replay its
                    // saved window in a loop.
                    eprintln!("unsupported game control ignored messageId={message_id}");
                    return Ok(Vec::new());
                }
            };
            Self::save_game_output(game, &mut output, self.native_physics_qa)?;
            return Ok(output);
        }
        if frame.sequence <= game.last_client_sequence {
            return Ok(vec![response(
                52,
                fields::encode_i32(game.last_client_sequence as i32),
            )?]);
        }
        let account_output = crate::economy::handle_account_request(
            &mut self.store,
            game.player,
            &self.catalog,
            message_id,
            payload,
        )
        .map_err(IdentityError::Store)?;
        let mut output = if let Some(messages) = account_output {
            messages.into_iter().map(encoded_response).collect()
        } else if let Some(output) = self
            .game_social_message(game, message_id, payload)
            .unwrap_or_else(|error| {
                // A rejected chat or voice request is client-facing noise, not
                // a transport failure: keep the game connection alive.
                eprintln!("game social message ignored messageId={message_id} error={error}");
                None
            })
        {
            output
        } else {
            match message_id {
                4 => self.game_scene_loaded(game, payload),
                1605 => self.game_player_detail(game, payload),
                1040 => Self::game_engine_version(game, payload),
                1716 => self.game_settings(game, payload),
                1841 | 1845 | 1847 => self.game_guide_event(game, message_id, payload),
                1999 => Self::game_uelog(payload),
                1001 => Self::game_string_report(payload),
                2002 => self.game_private_lobby_op(game, payload),
                // Native loading also starts the optional CCmini voice stream.
                // Consume its empty request without issuing external voice credentials.
                1804 if payload.is_empty() => Ok(Vec::new()),
                // Known message with a malformed payload still fails closed.
                1804 => Err(IdentityError::Protocol),
                1000 => self.game_gm_order(game, payload),
                4662 => self.game_blueprints(game, payload),
                4650 => self.game_save_blueprint(game, payload),
                4657 => Self::game_test_drive(game, payload),
                4655 => self.game_combat_garage(game, payload),
                4651 | 4673 | 4675 | 3950 => self.game_select_blueprint(game, message_id, payload),
                4850..=4852 => self.game_observe(game, message_id, payload),
                4853 => self.game_set_spectate_target(game, payload),
                4854 if payload.is_empty() => Ok(Vec::new()),
                4654 => Self::game_create_blueprint(payload),
                1033 => self.game_combat_actions_with_stage(game, payload),
                1034 => self.game_sniper_magnification(game, payload),
                1037 => self.game_repair_tank(game, payload),
                4670 => self.game_request_repair_with_kit(game, payload),
                4672 => self.game_request_repair(game, payload),
                3025 => self.game_arena_fire(game, payload),
                3020 => self.game_bullet_hit_with_stage(game, payload),
                3023 => self.game_bullet_hit_shield(game, payload),
                3030 => self.game_missile_fire(game, payload),
                3031 => self.game_missile_move(game, payload),
                3032 => self.game_missile_explode(game, payload),
                // Placement modules. The native client only sends the request:
                // Game3053 carries the ice wall pose, Game5000 the builder
                // block, and the placed object exists just from Game396 /
                // Game1620, so the answer has to reach every member.
                3045 => self.game_place_tank_projection(game, payload),
                3053 => self.game_place_ice_wall(game, payload),
                5000 => self.game_build_block(game, payload),
                5041 => self.game_bomb_self(game, payload),
                5668 => self.game_restore_vehicle_copy(game, payload),
                1041 => self.game_gravity_gun_shoot(game, payload),
                1042 => self.game_balloon_size(game, payload),
                5125 => self.game_perform_trumpet(game, payload),
                1038 => self.game_skill_keep_alive(game, payload),
                1044 => self.game_ejection_core_state(game, payload),
                3035 => self.game_aim_threat(game, payload),
                3047 | 3048 => self.game_relay_skill_entity(game, message_id, payload),
                // Turrets (`skill_auto_gun` / `skill_big_auto_gun`) report
                // their native hits through Game3049 instead of 3020.
                3049 => self.game_auto_gun_hit(game, payload),
                // `save:false` controls that were replayed inside the saved
                // window still have to settle their cursor.
                3042 => self.game_teleport_request(game, payload),
                // Settings' unstuck control is a saved empty request.
                4002 => self.game_unstuck_request(game, payload),
                3050 => self.game_hit_circuit_block(game, payload),
                // 3040/3041 normally arrive outside the save window, but a
                // replayed skill frame keeps its sequence. Routing it here
                // settles the cursor instead of failing the whole session.
                3034 | 1035 | 1036 | 1026 | 1027 | 1039 | 3024 | 3040 | 3041 => {
                    self.game_arena_combat_with_melee_stage(game, message_id, payload)
                }
                // Infinite-arena control messages: settle request, tank-plan
                // switch and the client revive request / self destruct.
                4991 | 4990 | 3022 | 3046 | 3026 => {
                    self.game_arena_rules(game, message_id, payload)
                }
                3027 => self.game_cleanup_self(game, payload),
                4630 => self.game_stage_play_request(game, payload),
                4635 => self.game_stage_restart(game, payload),
                4660 | 4661 => Self::game_stage_cinema(game, message_id, payload),
                4636 => self.game_stage_record_tank(game, payload),
                3210 => self.game_create_party(game, payload),
                3224 => self.game_save_party(game, payload),
                3200 => self.game_enter_party_editor(game, payload),
                3201 => self.game_enter_party(game, payload),
                5221 => self.game_create_party_room(game, payload),
                3202 => self.game_party_detail(game, payload),
                3222 => self.game_party_test_drive(game, payload),
                4830 => self.game_create_custom_room(game, payload),
                4831 => self.game_join_room_request(game, payload),
                4832 => self.game_start_custom_room(game, payload),
                4833 => self.game_room_ready(game, payload),
                4834 => self.game_leave_room(game, payload),
                4835 => self.game_query_room_info(game, payload),
                4837 => self.game_room_switch_seat(game, payload),
                5220 => self.game_switch_watcher(game, payload),
                3100 => self.game_create_editor_block(game, payload),
                3114 => self.game_create_editor_item(game, payload),
                3000 => self.game_save_tank(game, payload),
                3003 => self.game_editor_request(game, payload),
                3005 => self.game_close_without_save(game, payload),
                1021 => self.game_scene_leave(game, payload),
                1023 => self.game_scene_reenter(game, payload),
                1200 => self.game_match_request(game, payload),
                1201 => self.game_match_cancel(game, payload),
                1203 => match self.game_team_ready(game, payload) {
                    Ok(Some(frames)) => Ok(frames),
                    Ok(None) => self.game_match_ready(game, payload),
                    Err(error) => Err(error),
                },
                1204 => Self::game_rotate_scene(payload),
                1251 => self.game_team_leave(game, payload),
                1252 => self.game_team_invite(game, payload),
                1253 => self.game_team_accept(game, payload),
                1254 => self.game_team_reject(game, payload),
                1620 => self.game_relation_check_garage(game, payload),
                1621 => self.game_relation_check_invite(game, payload),
                1703 => Self::game_ranklist_query_team(payload),
                4631 => self.game_stage_start(game, payload),
                4633 => self.game_stage_rotate(game, payload),
                3007 => self.game_editor_state(game, payload),
                3008 => self.game_select_garage_core(game, payload),
                3009 => self.game_select_init_core(game, payload),
                4880 => self.game_select_tutorial_tank(game, payload),
                4881 if payload.is_empty() => Ok(Vec::new()),
                4881 => Err(IdentityError::Protocol),
                5452 | 2000 | 1029 => {
                    let mut frames = self.gameplay_message(game, message_id, payload)?;
                    if game.trial.is_some() && game.arena.is_some() {
                        frames.extend(self.game_trial_message(game, message_id, payload)?);
                    }
                    Ok(frames)
                },
                _ => {
                    // A single unimplemented request must not drop the game
                    // connection: the native client replays its pending frame
                    // after every reconnect and would otherwise loop forever.
                    // The line is printed once per id; a per-frame report
                    // (3023 before this patch) otherwise floods the log.
                    Self::note_unsupported_message(message_id);
                    Ok(Vec::new())
                }
            }?
        };
        if message_id == 4002 {
            // Game4002 is a saved request, but its pose/kinematic replies are
            // live controls and stay outside the replay window.
            for frame in &mut output {
                frame.sequence = 0;
            }
        } else {
            Self::save_game_output(game, &mut output, self.native_physics_qa)?;
        }
        game.last_client_sequence = frame.sequence;
        if game.last_client_sequence - game.last_client_confirmed >= 10 {
            output.push(response(
                52,
                fields::encode_i32(game.last_client_sequence as i32),
            )?);
            game.last_client_confirmed = game.last_client_sequence;
        }
        Ok(output)
    }

    fn game_confirm(
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some((confirmed, used)) = fields::read_i32(payload) else {
            return Ok(Vec::new());
        };
        if used != payload.len() || confirmed < 0 || confirmed as u32 >= game.next_sequence {
            // A stale or duplicate acknowledgement must not tear down the
            // session; the unconfirmed window stays queued for replay.
            return Ok(Vec::new());
        }
        game.unconfirmed
            .retain(|sequence, _| *sequence > confirmed as u32);
        Ok(Vec::new())
    }

    /// Take the whole seconds accumulated since the last flush once the
    /// throttle interval has passed. The running total stays in SQLite, so a
    /// reconnect resumes from the stored value instead of restarting at zero.
    fn take_play_credit(game: &mut GameSession, minimum_seconds: u64) -> Option<(PlayerId, u64)> {
        let elapsed = game.play_clock.elapsed().as_secs();
        if elapsed == 0 || elapsed < minimum_seconds {
            return None;
        }
        game.play_clock += Duration::from_secs(elapsed);
        Some((game.player, elapsed))
    }

    fn credit_play_time(&mut self, credit: Option<(PlayerId, u64)>) -> Result<(), IdentityError> {
        if let Some((player, seconds)) = credit {
            self.store
                .add_play_seconds(player, seconds)
                .map_err(IdentityError::Store)?;
        }
        Ok(())
    }

    /// Start a new play segment after a reconnect. Only the untallied clock is
    /// rebased; the total already persisted in SQLite remains intact.
    fn resume_play_segment(game: &mut GameSession) {
        game.play_clock = Instant::now();
    }

    /// Game16 heartbeat. The Game103 reply samples the running scene's clock.
    fn game_heartbeat(&mut self, game: &mut GameSession) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut output = vec![response(56, Vec::new())?];
        // Play time is throttled here as well as on the room tick, so a lobby
        // session without rooms still accumulates real time.
        self.credit_play_time(Self::take_play_credit(game, PLAY_TIME_FLUSH_SECONDS))?;
        // Online-time activities advance once per whole minute of a live
        // session; the clock only moves when the credited seconds are taken.
        if self.client.is_some() {
            let elapsed = game.online_clock.elapsed();
            if elapsed >= Duration::from_secs(60) {
                let seconds = elapsed.as_secs();
                let player = game.player;
                let granted =
                    self.client_activity_event(player, "online_seconds", seconds, None)?;
                game.online_clock += Duration::from_secs(seconds);
                game.online_seconds = game.online_seconds.saturating_add(seconds);
                output.extend(granted.into_iter().map(encoded_response));
            }
        }
        if game.arena.is_some() || game.scene_id != self.world.scene_id() {
            let room = game
                .arena
                .and_then(|id| self.rooms.get(id).map(|room| (id, room)));
            let observing = room
                .map(|(_, room)| room)
                .and_then(|room| room.members.get(&game.ticket))
                .is_some_and(|member| {
                    matches!(
                        member.participation,
                        crate::arena::Participation::Observing(_)
                    )
                });
            let (frame, probe_due) = identity_arena_control::ScenePhysicsHeartbeat::sample(
                &mut game.physics_heartbeat,
                game.scene_id,
                room.map(|(id, room)| (id, room.physics_epoch)),
                Instant::now(),
                !observing,
            );
            output.push(encoded_response(crate::arena_messages::physics_frame_cnt(
                frame,
            )));
            if probe_due {
                output.push(encoded_response(crate::arena_messages::toggle_simulate(frame, true)));
            }
        } else {
            game.physics_heartbeat = None;
        }
        Ok(output)
    }

    fn game_reconnect(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.game_binding.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let raw = input.bytes()?;
        input.finish()?;
        let connection_ticket: [u8; 32] =
            raw.try_into().map_err(|_| IdentityError::InvalidTicket)?;
        self.expire_disconnected_room_sessions_at(Instant::now())?;
        let Some((ticket, game)) = self.game_sessions.iter().find_map(|(ticket, slot)| {
            let game = slot.as_ref()?;
            (game.connection_ticket == connection_ticket).then_some((*ticket, game))
        }) else {
            return Ok(vec![response(51, Vec::new())?]);
        };
        self.enabled(game.player)?;
        self.reject_banned(game.player, game.client_ip)?;
        let player = game.player;
        let awaiting_fresh_lobby = game.fresh_room_resume.is_some();
        let arena = if awaiting_fresh_lobby {
            None
        } else {
            game.arena
        };
        let spectator_target = arena
            .and_then(|room_id| self.rooms.get(room_id))
            .and_then(|room| room.members.get(&ticket))
            .and_then(|member| match member.participation {
                crate::arena::Participation::Observing(target) => Some(target),
                _ => None,
            });
        let waiting_member = if arena.is_none() && !awaiting_fresh_lobby {
            self.lobby
                .as_ref()
                .map(|lobby| lobby.member_room(player).map_err(IdentityError::Store))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let lobby_watcher = if awaiting_fresh_lobby {
            None
        } else {
            self.lobby
                .as_ref()
                .and_then(|lobby| lobby.watcher_room(player).ok().flatten())
        };
        let room_watcher = lobby_watcher.is_some() && spectator_target.is_some();
        let waiting_watcher = if arena.is_none() && waiting_member.is_none() {
            lobby_watcher
        } else {
            None
        };
        let attach_social = self
            .social
            .as_ref()
            .is_some_and(|social| !social.is_online(player.get() as u64));
        let game = self
            .game_sessions
            .get_mut(&ticket)
            .and_then(Option::as_mut)
            .ok_or(IdentityError::InvalidTicket)?;
        game.enabled_checked_at = Instant::now();
        game.disconnected_at = None;
        game.retained_room = None;
        // The offline gap is not play time. Rebase the segment clock; the
        // total already flushed to SQLite stays untouched.
        Self::resume_play_segment(game);
        if let Some(old) = game
            .outbox
            .replace(std::sync::Arc::clone(&connection.outbox))
        {
            old.close();
        }
        game.generation += 1;
        connection.player = Some(game.player);
        connection.game_binding = Some(GameBinding {
            ticket,
            generation: game.generation,
        });
        let mut output = vec![
            response(50, Vec::new())?,
            response(52, fields::encode_i32(game.last_client_sequence as i32))?,
        ];
        output.extend(game.unconfirmed.values().cloned());
        game.last_client_confirmed = game.last_client_sequence;
        // The saved window still carries the scene's entry seed (110) from
        // before the disconnect, and 108 updates are unsaved, so replaying the
        // window alone would snap every body back to the entry point. End the
        // replay on the live pose of the room.
        // A reconnect reloads the scene, so the preparation gates must be
        // replayed while the window is still open. Game21 on the server side
        // already dropped them once play started.
        if arena.is_some_and(|room_id| {
            self.mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_preparing_capture)
        }) {
            let frames = arena
                .and_then(|room_id| self.rooms.get(room_id))
                .map(crate::arena::ArenaRoom::prepare_barrier_frames)
                .unwrap_or_default();
            output.extend(frames.into_iter().map(encoded_response));
        }
        if let Some(room) = arena.and_then(|room_id| self.rooms.get(room_id)) {
            for member in room.members.values() {
                if !member.entered || member.dismantled {
                    continue;
                }
                output.push(encoded_response(crate::arena_messages::physics_full(
                    member.player.id.get() as u64,
                    &member.snapshot,
                )));
                let dead_or_observing_capture = matches!(room.match_type(), 600 | 602 | 603 | 604)
                    && (matches!(
                        member.participation,
                        crate::arena::Participation::Observing(_)
                    ) || arena
                        .and_then(|room_id| self.mode_matches.get(&room_id))
                        .and_then(|mode| mode.participant_alive(member.player.id.get() as u64))
                        == Some(false));
                if member.player.id == player && !room_watcher && !dead_or_observing_capture {
                    // Mirror the entry/revive order: the pose seed is followed
                    // by the native-simulation release.
                    output.push(encoded_response(crate::arena_messages::client_kinematic(
                        member.snapshot.frame_cnt,
                        0,
                    )));
                }
            }
        }
        if room_watcher {
            let room_id = arena.ok_or(IdentityError::WrongPhase)?;
            if !self.capture_spectators.contains(&ticket) {
                self.capture_spectators
                    .insert(ticket, room_id, spectator_target.unwrap_or(0));
            }
            let observer = player.get() as u64;
            let (targets, current) = {
                let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
                (
                    crate::capture_spectator::observe_targets(room, observer),
                    self.capture_spectators
                        .get(&ticket)
                        .map(|entry| entry.target),
                )
            };
            output.push(encoded_response(
                crate::capture_spectator::encode_set_is_spectator(true),
            ));
            output.push(encoded_response(
                crate::capture_spectator::encode_observe_start(true, false),
            ));
            output.push(encoded_response(crate::arena_messages::toggle_simulate(
                0, false,
            )));
            if let Some((target, name)) = targets
                .iter()
                .find(|entry| Some(entry.0) == current)
                .or_else(|| targets.first())
            {
                output.push(encoded_response(
                    self.set_room_spectator_target(&ticket, room_id, *target, name)?,
                ));
            }
            output.push(encoded_response(
                crate::capture_spectator::encode_observe_list(
                    &targets.iter().map(|entry| entry.0).collect::<Vec<_>>(),
                ),
            ));
            if self
                .mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_ended)
                && let Some(frame) = self.spectator_settle_frame(room_id)
            {
                output.push(encoded_response(frame));
            }
        } else if let Some(room_id) = waiting_member.or(waiting_watcher) {
            output.extend(self.room_reconnect_frames(room_id)?);
        }
        if attach_social {
            output.extend(self.attach_social(player)?);
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby.mark_online(player).map_err(IdentityError::Store)?;
            if awaiting_fresh_lobby {
                // The pending lobby ACK owns room restoration.
            } else if room_watcher {
                if let Some(room_id) = arena
                    .and_then(|room_id| self.rooms.get(room_id))
                    .and_then(|room| room.lobby_room_id())
                {
                    lobby
                        .enter_watcher(player, room_id)
                        .map_err(IdentityError::Store)?;
                }
            } else if let Some(room_id) = waiting_watcher {
                lobby
                    .enter_watcher(player, room_id)
                    .map_err(IdentityError::Store)?;
            } else if waiting_member.is_some() {
                // The retained member row keeps its ready flag and seat.
            } else {
                match arena
                    .and_then(|room_id| self.rooms.get(room_id))
                    .and_then(|room| room.lobby_room_id())
                {
                    Some(room_id) => lobby
                        .enter_room(player, &ticket, room_id)
                        .map_err(IdentityError::Store)?,
                    None => lobby.leave_room(player).map_err(IdentityError::Store)?,
                }
            }
        }
        if let Some(room_id) = arena {
            self.join_arena_chat(ticket, player, room_id)?;
        }
        Ok(output)
    }

    fn login_reconnect(
        &self,
        connection: &ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::LoginAwaitVersion {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let raw = input.bytes()?;
        let _raw_ip = input.string()?;
        input.finish()?;
        let ticket: [u8; 32] = raw.try_into().map_err(|_| IdentityError::InvalidTicket)?;
        if self
            .game_sessions
            .values()
            .flatten()
            .any(|game| game.connection_ticket == ticket)
            || self.tickets.contains_key(&ticket)
        {
            return Err(IdentityError::Protocol);
        }
        let mut body = fields::encode_i32(1107);
        body.extend(fields::encode_uleb32(0));
        Ok(vec![response(214, body)?])
    }

    fn auth_verify(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::AuthAwaitVerify {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let auth_info = input.string()?;
        let _sys_info = input.string()?;
        let _can_sauth = input.u8()?;
        let _old_ticket = input.bytes()?;
        input.finish()?;

        let policy = penalty_gate::login_policy(self.penalties.path());
        if policy.verification_required {
            // The original auth group has no verification-code request field
            // (only the invite-code flow), so the gate fails closed instead of
            // pretending the check passed.
            eprintln!(
                "login policy: verification_required is set but the auth protocol has no verification request"
            );
            return Ok(vec![auth_error_frame("verification_required")?]);
        }
        let needs_registration_invite = matches!(local_auth_info(&auth_info)?,
            AuthInfo::Account { register: true, registration_invite: None, .. }) && !policy.allow_register;
        if policy.invite_code_required || needs_registration_invite {
            return self.request_auth_invite(connection, auth_info);
        }
        match self.complete_auth(connection, &auth_info, None) {
            Err(IdentityError::RegistrationInviteRequired) => {
                self.request_auth_invite(connection, auth_info)
            }
            Err(IdentityError::InvalidRegistrationInvite) => Ok(vec![auth_error_frame("invalid_registration_invite")?]),
            result => result,
        }
    }

    fn request_auth_invite(
        &self,
        connection: &mut ConnectionState,
        auth_info: Vec<u8>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        // The original client opens the invite panel only after the SDK-success
        // transition. This unregistered ticket cannot route until auth succeeds.
        let mut ticket = [0u8; 32];
        getrandom::fill(&mut ticket).map_err(|_| IdentityError::Random)?;
        let ticket_field = fields::encode_bytes(&ticket).map_err(|_| IdentityError::Protocol)?;
        connection.pending_auth = Some(auth_info);
        connection.pending_auth_ticket = Some(ticket);
        connection.phase = Phase::AuthAwaitInviteCode;
        Ok(vec![response(204, ticket_field)?, response(228, Vec::new())?])
    }

    /// Resolve the account and issue the Auth ticket. Runs after the optional
    /// native invite-code gate, which is why the raw auth-info bytes are kept
    /// on the connection.
    fn complete_auth(
        &mut self,
        connection: &mut ConnectionState,
        auth_info: &[u8],
        registration_invite: Option<&str>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let player = match local_auth_info(auth_info)? {
            AuthInfo::Local(player, credential) => {
                self.store
                    .authenticate(player, &credential)
                    .map_err(auth_error)?;
                player
            }
            AuthInfo::Account {
                register,
                email,
                password,
                registration_invite: embedded_invite,
            } => {
                let account = if register {
                    self.store
                        .register_account_with_invite(&email, &password, unix_millis()? / 1000,
                            registration_invite.or(embedded_invite.as_deref()))
                } else {
                    self.store.login_account(&email, &password)
                };
                account.map_err(auth_error)?.id
            }
        };
        // The Auth socket owns the only trustworthy address at this point.
        // `complete_auth` runs before any client-declared login IP exists.
        self.reject_banned(player, connection.peer_ip)?;
        let verified = if let Some(ticket) = connection.pending_auth_ticket.take() {
            self.tickets.insert(ticket, TicketGrant { player, stage: TicketStage::Auth, client_ip: None });
            None
        } else {
            let ticket = self.issue_ticket(player, TicketStage::Auth, None)?;
            let ticket_field = fields::encode_bytes(&ticket).map_err(|_| IdentityError::Protocol)?;
            Some(response(204, ticket_field)?)
        };
        let done = response(222, Vec::new())?;
        connection.player = Some(player);
        connection.phase = Phase::AuthVerified;
        Ok(verified.into_iter().chain(std::iter::once(done)).collect())
    }

    /// `s_verify_invite_code` (205) after `c_auth_request_invite_code` (228).
    fn auth_invite_code(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::AuthAwaitInviteCode {
            return Err(IdentityError::WrongPhase);
        }
        let (raw_code, used) = fields::read_string(payload).ok_or(IdentityError::Protocol)?;
        if used != payload.len() {
            return Err(IdentityError::Protocol);
        }
        let code = String::from_utf8(raw_code).map_err(|_| IdentityError::Protocol)?;
        let policy = penalty_gate::login_policy(self.penalties.path());
        if policy.verification_required {
            eprintln!(
                "login policy: verification_required is set but the auth protocol has no verification request"
            );
            return Ok(vec![auth_error_frame("verification_required")?]);
        }
        let pending = connection
            .pending_auth
            .clone()
            .ok_or(IdentityError::WrongPhase)?;
        let registration_invite_required = matches!(local_auth_info(&pending)?,
            AuthInfo::Account { register: true, registration_invite: None, .. }) && !policy.allow_register;
        let login_verified = connection.pending_login_invite.as_deref()
            .is_some_and(|previous| policy.invite_code_ok(previous));
        if policy.invite_code_required && !login_verified {
            if policy.invite_code_ok(&code) {
                if registration_invite_required {
                    connection.pending_login_invite = Some(code);
                    return Ok(vec![invite_code_result_frame(true, "")?, response(228, Vec::new())?]);
                }
            } else {
                connection.invite_attempts = connection.invite_attempts.saturating_add(1);
                if connection.invite_attempts >= 8 {
                    return Err(IdentityError::InvalidCredential);
                }
                return Ok(vec![invite_code_result_frame(false, "登录邀请码无效")?]);
            }
        }
        let invite = registration_invite_required.then_some(code.as_str());
        let completed = match self.complete_auth(connection, &pending, invite) {
            Ok(frames) => frames,
            Err(IdentityError::InvalidRegistrationInvite) => {
                connection.invite_attempts = connection.invite_attempts.saturating_add(1);
                if connection.invite_attempts >= 8 {
                    return Err(IdentityError::InvalidCredential);
                }
                return Ok(vec![invite_code_result_frame(false, "注册邀请码无效或已使用")?]);
            }
            Err(IdentityError::RegistrationInviteRequired) => {
                return Ok(vec![invite_code_result_frame(false, "请输入注册邀请码")?]);
            }
            Err(error) => return Err(error),
        };
        connection.pending_auth = None;
        connection.pending_login_invite = None;
        let mut output = vec![invite_code_result_frame(true, "")?];
        output.extend(completed);
        Ok(output)
    }

    fn auth_route(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(
            connection.phase,
            Phase::AuthAwaitVerify | Phase::AuthVerified
        ) {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let _version = input.u64()?;
        let raw_ticket = input.bytes()?;
        input.finish()?;
        let (auth_ticket, player, _) =
            self.ticket_for(&raw_ticket, TicketStage::Auth, connection.player)?;

        let ip = fields::encode_string(self.config.login_ip.as_bytes())
            .map_err(|_| IdentityError::Protocol)?;
        let next_ticket = self.issue_ticket(
            player,
            TicketStage::Login,
            connection.peer_ip.or(connection.client_ip),
        )?;
        let mut reply = fields::encode_bytes(&next_ticket).map_err(|_| IdentityError::Protocol)?;
        reply.extend(fields::encode_u32(self.config.login_group_id));
        reply.extend(ip);
        reply.extend(fields::encode_u32(self.config.login_port));
        let output = response(226, reply)?;
        self.tickets.remove(&auth_ticket);
        connection.player = Some(player);
        connection.phase = Phase::AuthLoginIssued;
        Ok(vec![output])
    }

    fn login_version(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::LoginAwaitVersion {
            return Err(IdentityError::WrongPhase);
        }
        let version =
            login_messages::decode_verify_version(payload).map_err(|_| IdentityError::Protocol)?;
        // Prefer the socket peer the runtime injected. The client-declared
        // raw_ip is only a fallback for in-process callers that have no
        // socket, so an IP ban can no longer be evaded by editing that field.
        let declared_ip = std::str::from_utf8(&version.raw_ip)
            .ok()
            .and_then(|value| value.trim().parse().ok());
        connection.client_ip = connection.peer_ip.or(declared_ip);
        let body = login_messages::encode_version_result(1).map_err(|_| IdentityError::Protocol)?;
        connection.phase = Phase::LoginAwaitTicket;
        Ok(vec![encoded_response(body)])
    }

    fn login_verify_ticket(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::LoginAwaitTicket {
            return Err(IdentityError::WrongPhase);
        }
        let request =
            login_messages::decode_verify_ticket(payload).map_err(|_| IdentityError::Protocol)?;
        let (ticket, player, _) =
            self.ticket_for(&request.ticket, TicketStage::Login, connection.player)?;
        self.reject_banned(player, connection.client_ip)?;
        let body = login_messages::encode_login_succ(player.get() as u64)
            .map_err(|_| IdentityError::Protocol)?;
        self.tickets.remove(&ticket);
        connection.player = Some(player);
        connection.phase = Phase::LoginAwaitChar;
        Ok(vec![encoded_response(body)])
    }

    fn login_char(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::LoginAwaitChar {
            return Err(IdentityError::WrongPhase);
        }
        login_messages::decode_login_char(payload).map_err(|_| IdentityError::Protocol)?;
        let player = connection.player.ok_or(IdentityError::WrongPhase)?;
        self.enabled(player)?;
        self.reject_banned(player, connection.client_ip)?;
        // Login succeeded. The verified login messages carry protocol/version,
        // IP and platform but no device identifier, so the device column stays
        // unwritten instead of being filled with a fabricated value.
        self.store
            .record_player_login(player, (unix_millis()? / 1000) as i64, None)
            .map_err(IdentityError::Store)?;
        let login_id = Self::random_login_id()?;
        let game_index = self.config.game_index;
        let server_time = (unix_millis()? / 1000) as i32;
        let ticket = self.issue_ticket(
            player,
            TicketStage::Game {
                login_id,
                game_index,
            },
            connection.client_ip,
        )?;
        let body = login_messages::encode_shake_hand_succ(&ShakeHandSucc {
            ticket: ticket.to_vec(),
            login_id,
            guid: player.get() as u64,
            game_index,
            gateway_ip: self.config.gateway_ip.as_bytes().to_vec(),
            gateway_port: self.config.gateway_port,
            server_time,
        })
        .map_err(|_| IdentityError::Protocol)?;
        connection.phase = Phase::LoginGameIssued;
        Ok(vec![encoded_response(body)])
    }

    fn login_ntp(&self, payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let original = input.u64()?;
        input.finish()?;
        let body = login_messages::encode_ntp_reply_init(&NtpReplyInit {
            orig_timestamp: original,
            recv_timestamp: unix_millis()?,
            offset: 0,
        })
        .map_err(|_| IdentityError::Protocol)?;
        Ok(vec![encoded_response(body)])
    }

    fn game_connect(
        &mut self,
        connection: &mut ConnectionState,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if connection.phase != Phase::GameAwaitConnect || connection.game_binding.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let game_index = input.u32()?;
        let raw_ticket = input.bytes()?;
        let login_id = input.u64()?;
        input.finish()?;

        let (ticket, player, client_ip) = self.ticket_for(
            &raw_ticket,
            TicketStage::Game {
                login_id,
                game_index,
            },
            connection.player,
        )?;
        self.reject_banned(player, client_ip)?;
        let entity = self.store.load(player).map_err(IdentityError::Store)?;
        self.starter_account(player)?;
        self.store
            .initialize_private_account(player, &self.catalog)
            .map_err(IdentityError::Store)?;
        self.store
            .initialize_private_trials(player, &self.config.private_trials)
            .map_err(IdentityError::Store)?;
        let mut account = self
            .store
            .account_sync_messages(player, &self.catalog)
            .map_err(IdentityError::Store)?;
        if let Some(dynamic) = self.client_shop_sync_frame(player)? {
            match account
                .iter()
                .position(|body| wire::decode_message_id(body).is_some_and(|(id, _)| id == 1631))
            {
                Some(position) => account[position] = dynamic,
                None => account.push(dynamic),
            }
        }
        let notices = self.client_notice_frames(player)?;
        let scene = self
            .world
            .enter(&entity, unix_millis()?, 1, None)
            .map_err(|_| IdentityError::Protocol)?;
        let scene_id = self.world.scene_id();
        let season = self.season_sync_frames();
        let mut output = vec![response(15, Vec::new())?];
        output.extend(scene.into_iter().map(encoded_response));
        output.extend(season.into_iter().map(encoded_response));
        output.extend(account.into_iter().map(encoded_response));
        output.extend(notices.into_iter().map(encoded_response));
        if !self
            .store
            .garage_cores(player)
            .map_err(IdentityError::Store)?
            .is_empty()
        {
            output.push(self.game_garage_core_sync(player)?);
        }
        output.push(self.game_init_core_sync(player)?);
        if self.social.is_some() {
            // `CHILD_SET_CHAT=2`; zero disables the minor-account chat filter
            // that otherwise blocks every lobby submission on the client.
            output.push(encoded_response(crate::social_messages::encode_child_sync(
                2, 0, 0,
            )));
        }
        self.expire_disconnected_room_sessions_at(Instant::now())?;
        let retained_key = self.game_sessions.iter().find_map(|(key, slot)| {
            let game = slot.as_ref()?;
            (game.player == player
                && game.disconnected_at.is_some()
                && game.retained_room.is_some())
            .then_some(*key)
        });
        let waiting_room = if let (Some(_), Some(lobby)) = (retained_key, self.lobby.as_ref()) {
            lobby
                .member_room(player)
                .map_err(IdentityError::Store)?
                .or(lobby.watcher_room(player).map_err(IdentityError::Store)?)
        } else {
            None
        };
        let resume = retained_key.and_then(|key| {
            let game = self.game_sessions.get(&key)?.as_ref()?;
            if let Some(arena) = game.arena {
                let room = self.rooms.get(arena)?;
                if !room.members.contains_key(&key)
                    || (self.lobby.is_some()
                        && room.lobby_room_id().is_some_and(|id| waiting_room != Some(id)))
                {
                    return None;
                }
                return Some((key, FreshRoomResume::Arena(arena)));
            }
            let room = waiting_room?;
            if matches!(game.fresh_room_resume, Some(FreshRoomResume::Arena(_)))
                || game.retained_room.is_some_and(|retained| retained.room_id != Some(room))
                || matches!(game.fresh_room_resume, Some(FreshRoomResume::Waiting(id)) if id != room)
            {
                return None;
            }
            Some((key, FreshRoomResume::Waiting(room)))
        });
        if let Some((key, resume)) = resume {
            let game = self
                .game_sessions
                .get_mut(&key)
                .and_then(Option::as_mut)
                .ok_or(IdentityError::InvalidTicket)?;
            game.outbox = Some(std::sync::Arc::clone(&connection.outbox));
            game.connection_ticket = ticket;
            game.client_ip = client_ip;
            game.generation += 1;
            game.phase = Phase::GameLoading;
            game.next_sequence = 1;
            game.last_client_sequence = 0;
            game.last_client_confirmed = 0;
            game.unconfirmed.clear();
            game.engine_version = None;
            game.enabled_checked_at = Instant::now();
            game.online_clock = Instant::now();
            Self::resume_play_segment(game);
            game.scene_id = scene_id;
            game.disconnected_at = None;
            game.retained_room = None;
            game.fresh_room_resume = Some(resume);
            game.lobby_room_return = None;
            connection.game_binding = Some(GameBinding {
                ticket: key,
                generation: game.generation,
            });
        } else {
            self.retire_player_game_sessions(player)?;
            connection.game_binding = Some(GameBinding {
                ticket,
                generation: 1,
            });
            self.game_sessions.insert(
                ticket,
                Some(GameSession {
                    player,
                    ticket,
                    connection_ticket: ticket,
                    client_ip,
                    outbox: Some(std::sync::Arc::clone(&connection.outbox)),
                    phase: Phase::GameLoading,
                    generation: 1,
                    next_sequence: 1,
                    engine_version: None,
                    last_client_sequence: 0,
                    last_client_confirmed: 0,
                    enabled_checked_at: Instant::now(),
                    online_clock: Instant::now(),
                    online_seconds: 0,
                    play_clock: Instant::now(),
                    unconfirmed: BTreeMap::new(),
                    scene_id,
                    physics_heartbeat: None,
                    trial: None,
                    arena: None,
                    leaving_arena: false,
                    disconnected_at: None,
                    retained_room: None,
                    fresh_room_resume: None,
                    retired_combat: None,
                pk_1201_handoff: None,
                    creative_garage: None,
                    tutorial_tank: None,
                    shop_test_drive_tank: None,
                    party_editor: None,
                    lobby_room_return: None,
                }),
            );
        }
        self.tickets.remove(&ticket);
        connection.player = Some(player);
        if let Some(lobby) = self.lobby.as_ref() {
            lobby.mark_online(player).map_err(IdentityError::Store)?;
        }
        output.extend(self.attach_social(player)?);
        match self.game_moments_unread_frames(player) {
            Ok(notices) => output.extend(notices),
            Err(error) => eprintln!("game sign-in could not read community badges: {error}"),
        }
        // Sent after the social/group 1502 so the admin record is the last
        // relation payload applied at login.
        if let Some(admin_data) = self.admin_level_body(player)? {
            output.push(encoded_response(admin_data));
        }
        eprintln!(
            "game_connect ids={:?}",
            output
                .iter()
                .map(|f| crate::wire::decode_message_id(&f.body).map(|(id, _)| id))
                .collect::<Vec<_>>()
        );
        Ok(output)
    }

    /// Retire a player's sessions when no room can be resumed or an admin bans it.
    fn retire_player_game_sessions(&mut self, player: PlayerId) -> Result<(), IdentityError> {
        let tickets: Vec<_> = self
            .game_sessions
            .iter()
            .filter(|(_, session)| {
                session
                    .as_ref()
                    .is_some_and(|session| session.player == player)
            })
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in tickets {
            let mut session = self
                .game_sessions
                .remove(&ticket)
                .expect("listed session slot")
                .expect("listed session is not temporarily taken");
            self.credit_play_time(Self::take_play_credit(&mut session, 1))?;
            if let Some(outbox) = session.outbox {
                outbox.close();
            }
            self.capture_spectators.remove(&ticket);
            if let Some(room) = session.arena {
                self.leave_arena_services(session.player.get() as u64, room)?;
                let recipients = self.rooms.leave(room, ticket);
                let had_recipients = !recipients.is_empty();
                let body = crate::arena_messages::delete_entity(player.get() as u64);
                for recipient in recipients {
                    self.deliver(recipient, vec![body.clone()])?;
                }
                // The room decides its squad from the member count, so a
                // retired ghost that leaves one human behind must restore it
                // exactly as a 1021 leave does.
                if had_recipients {
                    self.reconcile_room_bots(room, None)?;
                }
            }
            if let Some(lobby) = self.lobby.as_ref() {
                lobby
                    .leave_room(session.player)
                    .map_err(IdentityError::Store)?;
                lobby
                    .leave_watcher(session.player)
                    .map_err(IdentityError::Store)?;
            }
        }
        Ok(())
    }

    /// Retire room members whose transport closed and whose private-server
    /// grace window has elapsed. Tests pass `now` directly instead of sleeping.
    fn expire_disconnected_room_sessions_at(&mut self, now: Instant) -> Result<(), IdentityError> {
        let expired: Vec<_> = self
            .game_sessions
            .iter()
            .filter_map(|(ticket, session)| {
                let session = session.as_ref()?;
                let retained = session.retained_room?;
                room_disconnect_grace_expired(retained.until, now)
                    .then_some((*ticket, retained.room_id))
            })
            .collect();
        for (ticket, lobby_room) in expired {
            let Some(session) = self.game_sessions.remove(&ticket).and_then(|slot| slot) else {
                continue;
            };
            if let Some(outbox) = session.outbox {
                outbox.close();
            }
            let guid = session.player.get() as u64;
            self.capture_spectators.remove(&ticket);
            let room_update = session
                .arena
                .and_then(|room| self.rooms.get(room))
                .and_then(crate::arena::ArenaRoom::lobby_room_id)
                .or(lobby_room);
            if let Some(room) = session.arena {
                self.leave_arena_services(guid, room)?;
                let recipients = self.rooms.leave(room, ticket);
                let had_recipients = !recipients.is_empty();
                let body = crate::arena_messages::delete_entity(guid);
                for recipient in recipients {
                    self.deliver(recipient, vec![body.clone()])?;
                }
                if had_recipients {
                    self.reconcile_room_bots(room, None)?;
                }
            }
            if let Some(lobby) = self.lobby.as_ref() {
                lobby
                    .leave_room(session.player)
                    .map_err(IdentityError::Store)?;
                lobby
                    .leave_watcher(session.player)
                    .map_err(IdentityError::Store)?;
            }
            if let Some(room_id) = room_update {
                self.broadcast_room_state(
                    room_id,
                    crate::capture_spectator::ROOM_SYNC_ON_BACK_TO_LOBBY,
                    None,
                )?;
            }
            if let Some(social) = self.social.as_mut() {
                let outbound = social.detach(guid).map_err(IdentityError::Social)?;
                self.relay_outbound(guid, outbound)?;
            }
        }
        Ok(())
    }

    fn game_scene_loaded(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let scene_id = input.u64()?;
        input.finish()?;
        if game.phase == Phase::GameLoading
            && game.pk_1201_handoff.is_some_and(|handoff| handoff.is_stale_ack(scene_id))
        {
            // This is the old scene's exact ACK, not an ACK of the successor.
            // Normal saved-sequence handling in the caller still runs.
            return Ok(Vec::new());
        }
        if scene_id != game.scene_id {
            return Err(IdentityError::Protocol);
        }
        if game.phase != Phase::GameLoading {
            return Err(IdentityError::WrongPhase);
        }
        let guides = self
            .store
            .guide_progress(game.player)
            .map_err(IdentityError::Store)?;
        let stages = self
            .store
            .stage_progress(game.player)
            .map_err(IdentityError::Store)?;
        let guide_body = guides.encode_sync().map_err(|_| IdentityError::Protocol)?;
        let stage_body = stages.encode_sync().map_err(|_| IdentityError::Protocol)?;
        let fresh_resume = if game.scene_id == self.world.scene_id() {
            game.fresh_room_resume.take()
        } else {
            None
        };
        let lobby = game.scene_id == self.world.scene_id()
            && (game.arena.is_none() || fresh_resume.is_some());
        let mut room_return = None;
        if lobby {
            // The lobby ack ends any stage the client just left; its in-flight
            // stage frames were folded into the old trial until this point.
            if fresh_resume.is_none() {
                game.trial = None;
                game.arena = None;
                game.leaving_arena = false;
                game.retired_combat = None;
                game.pk_1201_handoff = None;
                game.party_editor = None;
                if let Some(lobby) = self.lobby.as_ref() {
                    lobby
                        .leave_room(game.player)
                        .map_err(IdentityError::Store)?;
                }
                room_return = game.lobby_room_return.take();
            }
        }
        game.phase = Phase::GameConnected;
        // A reconnect can ACK the lobby first. Only the successor's own ACK
        // consumes its pending handoff and releases the loading guard.
        if game.arena == Some(scene_id)
            && matches!(game.pk_1201_handoff, Some(Pk1201Handoff::Loading { .. }))
        {
            game.pk_1201_handoff = None;
            game.leaving_arena = false;
        }
        let mut output = vec![encoded_response(guide_body), encoded_response(stage_body)];
        if let Some(admin_data) = self.admin_level_body(game.player)? {
            output.push(encoded_response(admin_data));
        }
        if let Some(LobbyRoomReturn::Join(payload)) = room_return.as_ref() {
            output.extend(self.game_join_room(game, payload)?);
        } else if let Some(LobbyRoomReturn::Spectator(room_id)) = room_return {
            if let Some(lobby) = self.lobby.as_ref() {
                lobby
                    .enter_room(game.player, &game.ticket, room_id)
                    .map_err(IdentityError::Store)?;
                lobby
                    .leave_watcher(game.player)
                    .map_err(IdentityError::Store)?;
            }
            if let Some(state) = self.room_state_info(room_id)? {
                output.push(encoded_response(
                    crate::capture_spectator::encode_join_room_success(&state)
                        .map_err(|_| IdentityError::Protocol)?,
                ));
            }
            output.extend(self.broadcast_room_state(
                room_id,
                crate::capture_spectator::ROOM_SYNC_ON_BACK_ROOM,
                Some(game.ticket),
            )?);
        }
        if lobby {
            let party_ids = self
                .store
                .party_editor_ids(game.player)
                .map_err(IdentityError::Store)?;
            if !party_ids.is_empty() {
                output.push(encoded_response(
                    crate::party_messages::encode_sync_my_partys(&party_ids, &[]),
                ));
            }
            output.push(encoded_response(
                crate::arena_messages::encode_match_open_status(
                    &crate::arena_messages::private_match_entries(),
                )
                .map_err(|_| IdentityError::Protocol)?,
            ));
            // Recovered tutorial gate: mode_choose_new_panel asks
            // has_match_type_participated(603) before showing 600/604. This
            // private server has no finish counts; only the participation
            // array is populated.
            output.push(encoded_response(crate::arena_messages::encode_match_sync(
                &[603],
                &[],
                &[],
            )));
        }
        match fresh_resume {
            Some(FreshRoomResume::Waiting(room_id)) => {
                if let Some(lobby) = self.lobby.as_ref() {
                    let member = lobby
                        .member_room(game.player)
                        .map_err(IdentityError::Store)?;
                    let watcher = lobby
                        .watcher_room(game.player)
                        .map_err(IdentityError::Store)?;
                    if member == Some(room_id) || watcher == Some(room_id) {
                        output.extend(self.room_reconnect_frames(room_id)?);
                    }
                }
            }
            Some(FreshRoomResume::Arena(room_id)) => {
                if game.arena == Some(room_id)
                    && let Some(room) = self.rooms.get(room_id)
                    && room.members.contains_key(&game.ticket)
                {
                    game.scene_id = room.scene_id();
                    output.extend(self.game_scene_reenter(game, &[])?);
                }
            }
            None => {}
        }
        if !lobby && game.arena.is_some() && game.trial.is_none() {
            output.extend(
                self.game_arena_scene_ready(game)?
                    .into_iter()
                    .map(encoded_response),
            );
            output.extend(self.pk_1201_scene_ready(game, Instant::now())?);
            if self.social.is_some() {
                // The client consumes this as chat_combat_ban; zero explicitly
                // enables in-match chat for this private server.
                output.push(encoded_response(
                    crate::social_messages::encode_combat_chat_status(false),
                ));
            }
            self.join_arena_chat(
                game.ticket,
                game.player,
                game.arena.ok_or(IdentityError::WrongPhase)?,
            )?;
        } else if let Some(trial) = game.trial.as_ref() {
            // Stage scenes have no arena entry, so nothing else seeds the pose
            // or hands the tank to the client: only the ten-second heartbeat
            // sends 111 there, which leaves a levitator server-driven (and
            // planted on the ground) for its first seconds. Reuse the arena
            // entry order in this shared ACK branch: seed 110, arm 111, then
            // release the native body with 104.
            let snapshot = trial
                .snapshot()
                .copied()
                .unwrap_or_else(|| trial.initial_snapshot());
            output.push(encoded_response(crate::arena_messages::physics_full(
                game.player.get() as u64,
                &snapshot,
            )));
            output.push(encoded_response(crate::arena_messages::toggle_simulate(
                snapshot.frame_cnt,
                true,
            )));
            output.push(encoded_response(crate::arena_messages::client_kinematic(
                snapshot.frame_cnt,
                0,
            )));
            if let Some(room_id) = game.arena
                && let Some(room) = self.rooms.get(room_id)
                && let Some(member) = room.members.get(&game.ticket)
            {
                for (&key, block) in &member.health {
                    output.push(encoded_response(crate::arena_messages::combat_hp(
                        game.player.get() as u64, key, block.hp,
                    )));
                    output.push(encoded_response(crate::arena_messages::combat_hp_status(
                        game.player.get() as u64, key,
                        crate::arena::combat::hp_status(block.hp, block.max_hp),
                    )));
                }
            }
            if let Some(room_id) = game.arena
                && let Some(guid) = trial.first_stage_npc().or_else(|| trial.emp_stage_npc())
                && let Some(room) = self.rooms.get(room_id)
                && room.bots.actor(guid).is_some_and(|actor| actor.is_alive())
            {
                output.extend(room.bots.entry_frames(&self.config.combat)
                    .map_err(|_| IdentityError::Protocol)?.into_iter().map(encoded_response));
                output.extend(room.bots.initial_physics_frames_for(&[guid]).into_iter().map(encoded_response));
                if trial.stage() == crate::trial::EMP_STAGE_ID {
                    output.extend(room.bots.stage_shield_frames(guid).into_iter().map(encoded_response));
                }
            }
        }
        if let Some(LobbyRoomReturn::Match(match_type)) = room_return {
            output.extend(self.start_requested_match(game, match_type)?);
        }
        Ok(output)
    }

    fn game_guide_event(
        &self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::guides::GuideEvent;
        let mut input = Reader::new(payload);
        let id = input.u32()?;
        let text = if message_id == 1847 {
            Vec::new()
        } else {
            input.string()?
        };
        input.finish()?;
        let text = std::str::from_utf8(&text).map_err(|_| IdentityError::Protocol)?;
        let event = match message_id {
            1841 => GuideEvent::Started,
            1845 => GuideEvent::Completed,
            _ => GuideEvent::Activated,
        };
        self.store
            .record_guide_event(game.player, id, event, text)
            .map_err(IdentityError::Store)?;
        Ok(Vec::new())
    }

    fn game_settings(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(game.phase, Phase::GameLoading | Phase::GameConnected) {
            return Err(IdentityError::WrongPhase);
        }
        let player = game.player;
        let mut input = Reader::new(payload);
        let count = input.count()?;
        let mut names = Vec::new();
        for _ in 0..count {
            names.push(String::from_utf8(input.string()?).map_err(|_| IdentityError::Protocol)?);
        }
        if input.count()? != names.len() {
            return Err(IdentityError::Protocol);
        }
        let mut settings = Vec::new();
        for name in names {
            let (value, used) =
                fields::read_i32(input.remaining()).ok_or(IdentityError::Protocol)?;
            input.offset += used;
            settings.push((name, value));
        }
        input.finish()?;
        self.store
            .save_game_settings(player, &settings)
            .map_err(IdentityError::Store)?;
        Ok(Vec::new())
    }

    fn game_blueprints(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(game.phase, Phase::GameLoading | Phase::GameConnected) {
            return Err(IdentityError::WrongPhase);
        }
        let player = game.player;
        let mut input = Reader::new(payload);
        let mode = input.u32()?;
        input.finish()?;
        let mut records = self
            .store
            .blueprints(player, mode)
            .map_err(IdentityError::Store)?;
        if records.is_empty()
            && self
                .store
                .ensure_garage_blueprint(player, mode)
                .map_err(IdentityError::Store)?
                .is_some()
        {
            records = self
                .store
                .blueprints(player, mode)
                .map_err(IdentityError::Store)?;
        }
        eprintln!(
            "blueprint_sync garage_mode={mode} record_count={}",
            records.len()
        );
        let body = crate::blueprints::encode_sync_blueprints(mode, &records)
            .map_err(|_| IdentityError::Protocol)?;
        Ok(vec![encoded_response(body)])
    }

    /// Unimplemented game messages are logged once per id per process. The
    /// native client repeats per-frame reports (Game3031/Game3032 storms among
    /// them), and one line per frame makes the server log unreadable.
    fn note_unsupported_message(message_id: u16) {
        static REPORTED: std::sync::OnceLock<std::sync::Mutex<BTreeSet<u16>>> =
            std::sync::OnceLock::new();
        let reported = REPORTED.get_or_init(|| std::sync::Mutex::new(BTreeSet::new()));
        let Ok(mut reported) = reported.lock() else {
            return;
        };
        if reported.insert(message_id) {
            eprintln!("unsupported game message ignored messageId={message_id}");
        }
    }

    /// Game1023 reloads the active scene after a graphics setting change.
    fn game_scene_reenter(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase == Phase::GameLoading && game.pk_1201_handoff.is_some() {
            return if payload.is_empty() { Ok(Vec::new()) } else { Err(IdentityError::Protocol) };
        }
        if game.phase != Phase::GameConnected || !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let now = unix_millis()?;
        if let Some(entry) = self.capture_spectators.get(&game.ticket) {
            let frames = self
                .rooms
                .get_mut(entry.room_id)
                .ok_or(IdentityError::WrongPhase)?
                .entry_frames(game.ticket, now, None)
                .map_err(|_| IdentityError::Protocol)?;
            // Keep Game207 `c_create_tank_hero`: stock aim/threat/animator and
            // the spectator camera arm require the local player identity.
            // This path still never sends the local Game1000 combat tank.
            game.phase = Phase::GameLoading;
            let mut output = vec![response(220, Vec::new())?];
            output.extend(frames.into_iter().map(encoded_response));
            return Ok(output);
        }
        let frames = if let Some(trial) = game.trial.as_mut() {
            let player = self.store.load(game.player).map_err(IdentityError::Store)?;
            if let Some(room_id) = game.arena {
                let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
                let member = room.members.get(&game.ticket).ok_or(IdentityError::WrongPhase)?;
                trial.sync_live_plan(member.plan.clone());
                trial
                    .reentry_frames_with_world(&player, now, &self.config.combat, &mut room.world)
                    .map_err(|_| IdentityError::Protocol)?
            } else {
                trial
                    .reentry_frames(&player, now, &self.config.combat)
                    .map_err(|_| IdentityError::Protocol)?
            }
        } else if let Some(room_id) = game.arena {
            let marker = self.arena_starter_skill_marker(game.player, room_id)?;
            self.rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?
                .entry_frames(game.ticket, now, marker)
                .map_err(|_| IdentityError::Protocol)?
        } else {
            let player = self.store.load(game.player).map_err(IdentityError::Store)?;
            self.world
                .enter(&player, now, 0, None)
                .map_err(|_| IdentityError::Protocol)?
        };
        let mut frames = frames;
        if game.trial.as_ref().is_some_and(|trial| trial.stage() == crate::trial::SHIELD_STAGE_ID) {
            frames.extend(self.stage_1150_shield_sync_frames(game)?);
        }
        // Restore actual 1230 builder entities after the scene is recreated.
        if game.trial.as_ref().is_some_and(|trial| trial.stage() == crate::trial::BUILDER_STAGE_ID)
            && let Some(room_id) = game.arena
            && let Some(placed) = self.skill_placements.get(&room_id)
        {
            frames.extend(placed.iter().filter_map(|item| {
                let crate::arena_skills::PlacedKind::BuildBlock { block_type } = item.kind else {
                    return None;
                };
                Some(crate::arena_messages::create_build_block(
                    item.guid, item.pos, item.rot, block_type, item.owner,
                ))
            }));
        }
        if game.trial.is_none()
            && let Some(room_id) = game.arena
            && let Some(member) = self
                .rooms
                .get(room_id)
                .and_then(|room| room.members.get(&game.ticket))
        {
            frames.extend(crate::arena::combat::shield_spawn_frames(
                game.player.get() as u64,
                &member.plan,
            ));
        }
        game.phase = Phase::GameLoading;
        let mut output = vec![response(220, Vec::new())?];
        output.extend(frames.into_iter().map(encoded_response));
        Ok(output)
    }

    /// Game1021: reply with the saved `220` and re-enter this session's lobby.
    fn game_scene_leave(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase == Phase::GameLoading
            && let Some(handoff) = game.pk_1201_handoff
        {
            if !payload.is_empty() {
                return Err(IdentityError::Protocol);
            }
            if let Pk1201Handoff::Loading { old_scene } = handoff {
                let superseded_scene = game.scene_id;
                if let Some(room) = game.arena.and_then(|id| self.rooms.get_mut(id))
                    && let Some(round) = room.pk_1201_round.as_mut()
                {
                    round.invalidate();
                }
                game.pk_1201_handoff = None;
                game.leaving_arena = false;
                game.phase = Phase::GameConnected;
                let frames = self.game_scene_leave(game, payload)?;
                game.pk_1201_handoff = Some(Pk1201Handoff::Leaving {
                    old_scene, superseded_scene,
                });
                eprintln!("pk 1201 handoff cancelled: player left during scene loading");
                return Ok(frames);
            }
            return Ok(Vec::new()); // The requested lobby transition is already in progress.
        }
        if game.phase != Phase::GameConnected || !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        if game.trial.is_none() && game.arena.is_none() {
            return Err(IdentityError::WrongPhase);
        }
        let mut output = vec![response(220, Vec::new())?];
        if let Some(room) = game.arena {
            output.extend(self.leave_arena_services(game.player.get() as u64, room)?);
        }
        if let Some(room) = game.arena.take() {
            game.party_editor = None;
            game.leaving_arena = true;
            game.retired_combat = Some(crate::arena::combat::RetiredCombat::from_member(
                self.rooms.get(room).ok_or(IdentityError::WrongPhase)?,
                game.ticket,
            ));
            let recipients = self.rooms.leave(room, game.ticket);
            let had_recipients = !recipients.is_empty();
            let body = crate::arena_messages::delete_entity(game.player.get() as u64);
            for ticket in recipients {
                self.deliver(ticket, vec![body.clone()])?;
            }
            if had_recipients {
                self.reconcile_room_bots(room, None)?;
            }
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .leave_room(game.player)
                .map_err(IdentityError::Store)?;
        }
        let entity = self.store.load(game.player).map_err(IdentityError::Store)?;
        game.scene_id = self.world.scene_id();
        // The trial stays alive until the lobby scene ack: the client may still
        // have stage frames in flight, and they must not reach the lobby.
        game.phase = Phase::GameLoading;
        output.extend(
            self.world
                .enter(&entity, unix_millis()?, 0, None)
                .map_err(|_| IdentityError::Protocol)?
                .into_iter()
                .map(encoded_response),
        );
        Ok(output)
    }

    /// Game531 supplies the original info_scene key to the preparation preview.
    fn game_rotate_scene(payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let match_type = input.u16()?;
        input.finish()?;
        let Some(scene) = crate::arena_messages::private_match_scene(match_type) else {
            return Ok(Vec::new());
        };
        let mut output = fields::encode_u16(match_type);
        output.extend(fields::encode_u16(scene));
        Ok(vec![response(531, output)?])
    }

    /// Game1703 `s_ranklist_query_team(rl_id, guids)`. Opening the competitive
    /// 600 preview sets `_waiting_mem_info` in `mode_preview_panel` and only
    /// the Game671 `c_ranklist_team` handler clears it; the casual 604 row
    /// never clears that shared flag on its own. Answering with the requested
    /// rl_id and empty private-ladder arrays keeps the native match button
    /// live without inventing ranked data.
    fn game_ranklist_query_team(payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let (rl_id, used) = fields::read_u32(payload).ok_or(IdentityError::Protocol)?;
        let input = &payload[used..];
        let (count, used) = fields::decode_uleb32(input).ok_or(IdentityError::Protocol)?;
        let bytes = count.checked_mul(8).ok_or(IdentityError::Protocol)?;
        if input.len() != used + bytes {
            return Err(IdentityError::Protocol);
        }
        Ok(vec![encoded_response(
            crate::arena_messages::encode_ranklist_team(rl_id, &[], &[], &[]),
        )])
    }

    fn load_party_record(&mut self, party_id: u64) -> Result<Option<PartyRecord>, IdentityError> {
        if let Some(record) = self.parties.get(party_id) {
            return Ok(Some(record.clone()));
        }
        let Some(row) = self
            .store
            .load_party_editor(party_id)
            .map_err(IdentityError::Store)?
        else {
            return Ok(None);
        };
        let blocks = PartyCircuit::decode_blocks(&row.blocks).ok_or(IdentityError::Protocol)?;
        let items = PartyCircuit::decode_items(&row.items).ok_or(IdentityError::Protocol)?;
        let record = PartyRecord {
            party_id: row.party_id,
            owner: row.owner,
            name: row.name.clone(),
            desc: row.name,
            introduction: row.introduction,
            common_config: row.common_config,
            game_type_config: row.game_type_config,
            editor_match_type: row.editor_match_type,
            scene_type: row.scene_type,
            blocks,
            items,
            updated_at: row.updated_at.max(0) as u64,
        };
        self.parties.insert(record.clone());
        Ok(Some(record))
    }

    fn persist_party_record(&self, record: &PartyRecord) -> Result<(), IdentityError> {
        self.store
            .save_party_editor(&PartyEditorRecord {
                party_id: record.party_id,
                owner: record.owner,
                name: record.name.clone(),
                introduction: record.introduction.clone(),
                common_config: record.common_config.clone(),
                game_type_config: record.game_type_config.clone(),
                editor_match_type: record.editor_match_type,
                scene_type: record.scene_type,
                blocks: PartyCircuit::encode_blocks(&record.blocks),
                items: PartyCircuit::encode_items(&record.items),
                created_at: 0,
                updated_at: record.updated_at as i64,
            })
            .map_err(IdentityError::Store)
    }

    fn party_sync_frames(
        &self,
        player: PlayerId,
        record: &PartyRecord,
        include_setting: bool,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let ids = self
            .store
            .party_editor_ids(player)
            .map_err(IdentityError::Store)?;
        let detail = crate::party_messages::PartyData::from_record(record);
        let mut output = vec![
            encoded_response(crate::party_messages::encode_sync_my_partys(&ids, &[])),
            encoded_response(
                crate::party_messages::encode_party_detail(&detail)
                    .map_err(|_| IdentityError::Protocol)?,
            ),
        ];
        if include_setting {
            output.push(encoded_response(
                crate::party_messages::encode_sync_party_setting(
                    &record.name,
                    &record.introduction,
                    record.party_id,
                    0,
                    &record.common_config,
                    &record.game_type_config,
                )
                .map_err(|_| IdentityError::Protocol)?,
            ));
        }
        Ok(output)
    }

    /// Game3210 `s_create_party`: allocate and persist one editable party.
    fn game_create_party(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::party_messages::decode_create_party(payload)
            .map_err(|_| IdentityError::Protocol)?;
        if game.phase != Phase::GameConnected {
            return Err(IdentityError::WrongPhase);
        }
        let party_id = self
            .store
            .next_party_editor_id()
            .map_err(IdentityError::Store)?;
        let name = format!("Party {party_id}");
        let record = PartyRecord {
            party_id,
            owner: game.player.get() as u64,
            name: name.clone(),
            desc: name,
            introduction: String::new(),
            common_config: serde_json::json!({
                "editor_match_type": request.editor_match_type,
                "scene_type": request.scene_type,
            })
            .to_string(),
            game_type_config: "{}".to_owned(),
            editor_match_type: request.editor_match_type,
            scene_type: request.scene_type,
            blocks: Vec::new(),
            items: Vec::new(),
            updated_at: now_seconds(),
        };
        self.persist_party_record(&record)?;
        self.parties.insert(record.clone());
        // Private-server policy: the native creation panel only sends 3210,
        // so enter the new editor immediately after publishing its detail.
        let mut output = self.party_sync_frames(game.player, &record, false)?;
        let mut enter = fields::encode_u64(party_id);
        enter.extend(fields::encode_u32(request.editor_match_type));
        enter.extend(fields::encode_u32(request.scene_type));
        output.extend(self.game_enter_party_editor(game, &enter)?);
        Ok(output)
    }

    /// Game3200 `s_enter_party_editor`: owner check, party sync, then the same
    /// 521/524/522/45/207/529 entry path used by Game1200 with match type 2001.
    fn game_enter_party_editor(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::party_messages::decode_enter_party_editor(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(record) = self.load_party_record(request.party_id)? else {
            return Ok(Vec::new());
        };
        if record.owner != game.player.get() as u64
            || request.editor_match_type != record.editor_match_type
            || request.scene_type != record.scene_type
        {
            return Ok(Vec::new());
        }
        if game.arena.is_some() {
            if game.party_editor == Some(record.party_id) {
                return self.party_sync_frames(game.player, &record, true);
            }
            return Ok(Vec::new());
        }
        if game.phase != Phase::GameConnected {
            return Err(IdentityError::WrongPhase);
        }
        let mut output = self.party_sync_frames(game.player, &record, true)?;
        game.party_editor = Some(record.party_id);
        let frames = self.game_match_enter(game, 2001, Some((record.party_id, None, None)))?;
        let cleared = frames
            .iter()
            .any(|frame| frame.body == crate::arena_messages::encode_matching_clear());
        if cleared {
            game.party_editor = None;
        }
        output.extend(frames);
        Ok(output)
    }

    /// Game3202 `s_req_party_detail`.
    fn game_party_detail(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let party_id = crate::party_messages::decode_req_party_detail(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(record) = self.load_party_record(party_id)? else {
            return Ok(Vec::new());
        };
        let playing_room = self.rooms.ids().into_iter().any(|id| {
            self.rooms.get(id).is_some_and(|room| {
                room.party_editor == Some(party_id)
                    && u32::from(room.match_type) == record.editor_match_type
            })
        });
        if record.owner != game.player.get() as u64 && !playing_room {
            return Ok(Vec::new());
        }
        let detail = crate::party_messages::PartyData::from_record(&record);
        Ok(vec![encoded_response(
            crate::party_messages::encode_party_detail(&detail)
                .map_err(|_| IdentityError::Protocol)?,
        )])
    }

    /// Game3042 `s_teleport_request { member_id:uint64 }`. The teammate
    /// `BtnFollow` row in `main_core_panel` asks the server to fly the sender
    /// to that member; the native answer is 340 `c_teleport_aircraft_spawn`
    /// with 344 `c_teleport_sync`, then 341 rope, 343 fly and 342 finish,
    /// which is exactly what `xgame/system/teleport.nxs` consumes.
    fn game_teleport_request(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(member_id) = crate::arena_skills::decode_teleport_request(payload) else {
            eprintln!("teleport ignored: undecodable member id");
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let requester = game.player.get() as u64;
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(Vec::new());
        };
        let Some(member) = room.members.get(&game.ticket) else {
            return Ok(Vec::new());
        };
        if !member.entered
            || member.dismantled
            || member.participation != crate::arena::Participation::Combat
        {
            return Ok(Vec::new());
        }
        if member_id == requester
            || crate::arena_skills::team_of(room, requester)
                != crate::arena_skills::team_of(room, member_id)
        {
            eprintln!("teleport ignored: member {member_id} is not a teammate");
            return Ok(Vec::new());
        }
        let Some(target) = room
            .members
            .values()
            .find(|other| {
                other.entered && !other.dismantled && other.player.id.get() as u64 == member_id
            })
            .map(|other| other.snapshot)
        else {
            eprintln!("teleport ignored: member {member_id} is not in this scene");
            return Ok(Vec::new());
        };
        if target.pos.iter().any(|value| !value.is_finite()) {
            return Ok(Vec::new());
        }
        // `on_finish` spawns the plane one SPAWN_POS_DISTANCE behind the
        // destination along the tank's own heading and SPAWN_POS_HEIGHT up.
        let forward = rotate_vector(member.snapshot.rotation, [0.0, 0.0, 1.0]);
        let spawn = crate::arena_skills::teleport_spawn_pos(target.pos, forward);
        let aircraft = crate::arena_skills::next_placed_guid();
        let spawn_frame =
            crate::arena_skills::teleport_spawn_frame(requester, aircraft, spawn, target.pos);
        let sync_frame = crate::arena_skills::teleport_sync_frame(
            requester,
            member.snapshot.pos,
            member.snapshot.rotation,
            aircraft,
            crate::arena_skills::TELEPORT_PHASE_COME,
            target.pos,
        );
        let tickets: Vec<_> = room
            .members
            .iter()
            .filter(|(_, other)| other.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        self.teleport_flights
            .entry(room_id)
            .or_default()
            .push(TeleportFlight {
                requester: game.ticket,
                player: requester,
                aircraft,
                dst: target.pos,
                next_message: 341,
                next_phase: crate::arena_skills::TELEPORT_PHASE_ROPE,
                due: Instant::now()
                    + Duration::from_secs_f32(crate::arena_skills::TELEPORT_COME_TIME),
            });
        for ticket in tickets {
            self.deliver(ticket, vec![spawn_frame.clone(), sync_frame.clone()])?;
        }
        Ok(Vec::new())
    }

    /// Game3050 `s_hit_circuit_block`: a projectile hit on one circuit block,
    /// keyed exactly like `del_circuit_data`. This server stores circuit blocks
    /// only in the party editor, where they are scenery, and has no circuit
    /// race scene yet, so there is no block to remove: the frame is decoded and
    /// validated so the client stops replaying an unsupported control, and the
    /// native combat result (`c_del_circuit_block_combat`, 1693) stays unused
    /// until that scene exists.
    fn game_hit_circuit_block(
        &mut self,
        _game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(hit) = crate::arena_skills::decode_hit_circuit_block(payload) else {
            eprintln!("circuit hit ignored: undecodable block key");
            return Ok(Vec::new());
        };
        eprintln!(
            "circuit hit has no destructible state: type={} rot={} pos={:?} instigator={} bullet={}",
            hit.circuit_block_type, hit.local_rot, hit.local_pos, hit.instigator, hit.bullet_id
        );
        Ok(Vec::new())
    }

    /// Game3100 `s_create_editor_block` from the native circuit builder.
    fn game_create_editor_block(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::party_messages::decode_create_editor_block(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(party_id) = game.party_editor else {
            return Ok(Vec::new());
        };
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let in_editor = self.rooms.get(room_id).is_some_and(|room| {
            room.party_editor == Some(party_id)
                && room.match_type == 2001
                && room.members.contains_key(&game.ticket)
        });
        if !in_editor {
            return Ok(Vec::new());
        }
        let Some(mut record) = self.load_party_record(party_id)? else {
            return Ok(Vec::new());
        };
        if record.owner != game.player.get() as u64 {
            return Ok(Vec::new());
        }
        let mut circuit = PartyCircuit::from_record(&record);
        if circuit.blocks.iter().any(|existing| {
            existing.type_id == request.block_info.type_id
                && existing.rot == request.block_info.rot
                && existing.local_pos == request.block_info.local_pos
                && existing.cells_x == request.block_info.cells_x
                && existing.cells_y == request.block_info.cells_y
                && existing.cells_z == request.block_info.cells_z
        }) {
            return Ok(Vec::new());
        }
        let block = CircuitBlock {
            guid: circuit.next_guid(),
            ..request.block_info
        };
        if circuit.add_block(block.clone()).is_err() {
            return Ok(Vec::new());
        }
        circuit.apply_to(&mut record);
        record.updated_at = now_seconds();
        self.persist_party_record(&record)?;
        self.parties.insert(record);
        Ok(vec![encoded_response(
            crate::party_messages::encode_create_circuit_block(&block),
        )])
    }

    /// Game3114 `s_create_editor_item`.
    fn game_create_editor_item(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::party_messages::decode_create_editor_item(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(party_id) = game.party_editor else {
            return Ok(Vec::new());
        };
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let in_editor = self.rooms.get(room_id).is_some_and(|room| {
            room.party_editor == Some(party_id)
                && room.match_type == 2001
                && room.members.contains_key(&game.ticket)
        });
        if !in_editor {
            return Ok(Vec::new());
        }
        let Some(mut record) = self.load_party_record(party_id)? else {
            return Ok(Vec::new());
        };
        if record.owner != game.player.get() as u64 {
            return Ok(Vec::new());
        }
        let mut circuit = PartyCircuit::from_record(&record);
        if circuit.items.iter().any(|existing| {
            existing.type_id == request.item_info.type_id
                && existing.rot == request.item_info.rot
                && existing.pos == request.item_info.pos
                && existing.custom_data == request.item_info.custom_data
        }) {
            return Ok(Vec::new());
        }
        let item = PartyItem {
            guid: circuit.next_guid(),
            ..request.item_info
        };
        if circuit.add_item(item.clone()).is_err() {
            return Ok(Vec::new());
        }
        circuit.apply_to(&mut record);
        record.updated_at = now_seconds();
        self.persist_party_record(&record)?;
        self.parties.insert(record);
        Ok(vec![encoded_response(
            crate::party_messages::encode_create_circuit_item(&item)
                .map_err(|_| IdentityError::Protocol)?,
        )])
    }

    /// Game3222 `s_party_test_drive`: enter the requested match type with this
    /// party's persisted circuit loaded after the scene ACK.
    fn game_party_test_drive(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::party_messages::decode_party_test_drive(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Ok(match_type) = u16::try_from(request.match_type) else {
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        };
        let Some(record) = self.load_party_record(request.party_id)? else {
            return Ok(Vec::new());
        };
        if record.owner != game.player.get() as u64 {
            return Ok(Vec::new());
        }
        let Ok(scene_type) = u16::try_from(request.scene_type) else {
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        };
        if game.arena.is_some() {
            return Ok(Vec::new());
        }
        if game.phase != Phase::GameConnected {
            return Err(IdentityError::WrongPhase);
        }
        let mut output = self.party_sync_frames(game.player, &record, true)?;
        game.party_editor = Some(request.party_id);
        let frames = self.game_match_enter(
            game,
            match_type,
            Some((request.party_id, Some(scene_type), Some(1))),
        )?;
        let cleared = frames
            .iter()
            .any(|frame| frame.body == crate::arena_messages::encode_matching_clear());
        if cleared {
            game.party_editor = None;
        }
        output.extend(frames);
        Ok(output)
    }

    /// Shared matching entry used by Game1200, Game3200 and Game3222. A party
    /// editor passes its id so the room is scoped to that party instead of
    /// being reused by another editor with the same match type.
    fn game_match_enter(
        &mut self,
        game: &mut GameSession,
        mut match_type: u16,
        editor_party: Option<(u64, Option<u16>, Option<usize>)>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.arena.is_some() {
            // A second match request while already in a room is ignored.
            return Ok(Vec::new());
        }
        if game.phase != Phase::GameConnected
            || game.scene_id != self.world.scene_id()
            || game.trial.is_some()
        {
            return Err(IdentityError::WrongPhase);
        }
        if match_type == 0 && editor_party.is_some() {
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        }
        let selected_room = if editor_party.is_some() {
            None
        } else if let Some(lobby) = self.lobby.as_ref() {
            let pending = lobby
                .take_pending_room(game.player)
                .map_err(IdentityError::Store)?
                .filter(|id| match_type != 0 && crate::lobby_rooms::find_room(*id).is_some());
            match pending {
                Some(id) => lobby.configured_room(id),
                None => lobby.configured_room_for_match_type(match_type),
            }
            .map_err(IdentityError::Store)?
        } else {
            crate::lobby_rooms::room_for_match_type(match_type)
        };
        if let Some(room) = &selected_room {
            match_type = room.match_type;
        }
        if match_type != 0 {
            match modes::registry::capability_for(match_type) {
                Some(capability) if !capability.is_implemented() => {
                    let rule =
                        modes::registry::get(match_type).expect("capability came from registry");
                    eprintln!(
                        "mode_capability match_type={match_type} family={} scene={:?} status={}",
                        rule.family.as_str(),
                        rule.scene,
                        capability.diagnostic()
                    );
                }
                None => eprintln!(
                    "mode_capability match_type={match_type} family=unknown status=missing info_match row"
                ),
                Some(_) => {}
            }
        }
        // A match type without a scene row cannot enter. Answer with the native
        // matching clear so the client sees a failure instead of a silent queue.
        if match_type != 0
            && editor_party.and_then(|(_, scene, _)| scene).is_none()
            && crate::arena_messages::private_match_scene(match_type).is_none()
        {
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        }
        let mut tutorial_plan = if match_type == 603 {
            game.tutorial_tank
                .and_then(crate::world::recovered_tank_blueprint)
        } else {
            None
        };
        if let Some(plan) = tutorial_plan.as_mut() {
            plan.id = 101;
        }
        let mut shop_plan = if match_type == 402 {
            game.shop_test_drive_tank
                .map(|tank| crate::world::recovered_tank_blueprint(tank).ok_or(IdentityError::Protocol))
                .transpose()?
        } else {
            None
        };
        if let Some(plan) = shop_plan.as_mut() {
            // A transient garage-8 slot for the native block-shop fight data.
            // No player garage record is created or selected.
            plan.id = 801;
        }
        let training: Option<(&str, u32, &[u32])> = match match_type {
            300 | 301 => Some(("train", 3, &[3, 17, 4, 1, 18, 10, 5, 14, 15])),
            400 | 401 => Some(("single_train", 2, &[2])),
            402 => Some(("block_shop", 8, &[8])),
            603 => Some(("energy", 1, &[1])),
            _ => None,
        };
        let plan = if let Some(plan) = shop_plan.or(tutorial_plan) {
            plan
        } else if let Some((game_type, default_garage, allowed)) = training {
            let garage = game
                .creative_garage
                .filter(|mode| allowed.contains(mode))
                .unwrap_or(default_garage);
            match self
                .store
                .selected_blueprint(game.player, garage)
                .map_err(IdentityError::Store)?
            {
                Some(index) => self.stored_plan(game.player, index)?,
                None => {
                    // Private-server first vehicle: the selected core alone, until
                    // the player applies or saves a design in the native editor.
                    let core = self
                        .store
                        .game_init_cores(game.player)
                        .map_err(IdentityError::Store)?
                        .into_iter()
                        .find(|(kind, _)| kind == game_type)
                        .map(|(_, core)| core)
                        .unwrap_or(1001);
                    let mut plan = crate::trial_messages::BlueprintData::stage_core(b"", 0);
                    plan.id = garage * 100 + 1;
                    plan.plan[0].block_type = core;
                    crate::trial_messages::StaticBlueprintData::from_blueprint(&plan)
                }
            }
        } else if identity_football_garage::is_football_match(match_type, editor_party.is_some()) {
            self.football_blueprint(game.player, None)?.plan
        } else if editor_party.is_some() {
            match self
                .store
                .active_combat_blueprint(game.player)
                .map_err(IdentityError::Store)?
            {
                Some(index) => self.stored_plan(game.player, index)?,
                None => self.config.starter_blueprint.clone(),
            }
        } else if match_type == 0 {
            match self
                .store
                .active_combat_blueprint(game.player)
                .map_err(IdentityError::Store)?
            {
                Some(index) => self.stored_plan(game.player, index)?,
                None => self.config.starter_blueprint.clone(),
            }
        } else {
            let index = self
                .store
                .active_combat_blueprint(game.player)
                .map_err(IdentityError::Store)?
                .ok_or(IdentityError::Protocol)?;
            self.stored_plan(game.player, index)?
        };
        // Do not rely on the garage save carrying a skill_plan. Older saves and
        // the starter plan can be empty; every entry path must bind the same
        // recovered weapon rows before the Game1000 frame is built.
        let plan = self.bind_combat_entry_plan(plan);
        if let Some(room) = &selected_room {
            let scene_plan = crate::arena::instantiate_blueprint(&plan);
            let load = crate::lobby_rooms::blueprint_load(&self.config.combat, &scene_plan);
            if load > room.load_limit {
                eprintln!(
                    "lobby_load_rejected player={} room={} load={} limit={}",
                    game.player.get(),
                    room.id,
                    load,
                    room.load_limit
                );
                return Ok(vec![encoded_response(
                    crate::arena_messages::encode_matching_clear(),
                )]);
            }
        }
        let player = self.store.load(game.player).map_err(IdentityError::Store)?;
        let room_id = if let Some((party_id, scene_type, capacity)) = editor_party {
            let capacity = match capacity.or_else(|| crate::world::arena_room_capacity(match_type)) {
                Some(default) => Some(
                    self.store
                        .arena_capacity(match_type, default)
                        .map_err(IdentityError::Store)?
                        .min(default),
                ),
                None => None,
            };
            match self.rooms.join_party_editor(
                match_type,
                party_id,
                scene_type,
                capacity,
                self.config.arena_collision_id,
                game.ticket,
                player,
                &plan,
                &self.config.combat,
            ) {
                Ok(room_id) => room_id,
                Err(error) => {
                    eprintln!(
                        "party editor join rejected player={} party={party_id} error={error:?}",
                        game.player.get()
                    );
                    return Ok(vec![encoded_response(
                        crate::arena_messages::encode_matching_clear(),
                    )]);
                }
            }
        } else if let Some(room) = &selected_room {
            match self.rooms.join_lobby_room(
                room,
                self.config.arena_collision_id,
                game.ticket,
                player,
                &plan,
                &self.config.combat,
            ) {
                Ok(room_id) => room_id,
                Err(error) => {
                    eprintln!(
                        "lobby join rejected player={} room={} error={error:?}",
                        game.player.get(),
                        room.id
                    );
                    return Ok(vec![encoded_response(
                        crate::arena_messages::encode_matching_clear(),
                    )]);
                }
            }
        } else {
            let default = crate::world::arena_room_capacity(match_type)
                .ok_or(IdentityError::Protocol)?;
            let capacity = self
                .store
                .arena_capacity(match_type, default)
                .map_err(IdentityError::Store)?;
            self.rooms
                .join_match_with_capacity(
                    match_type,
                    self.config.arena_collision_id,
                    capacity,
                    game.ticket,
                    player,
                    &plan,
                    &self.config.combat,
                )
                .map_err(|_| IdentityError::Protocol)?
        };
        if match_type == 1201
            && self.rooms.get(room_id).is_some_and(|room| room.scene_id() & 0xff == 36)
        {
            let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
            room.settle_entry_spawn();
            if identity_pk_1201_scene::entry_pose(room, game.ticket).is_none() {
                eprintln!("pk 1201 entry rejected: scene 36 geometry or separated supported pose unavailable");
                self.rooms.leave(room_id, game.ticket);
                return Ok(vec![encoded_response(crate::arena_messages::encode_matching_clear())]);
            }
        }
        game.arena = Some(room_id);
        // The preview is scoped to the match following its Game4657 request.
        game.shop_test_drive_tank = None;
        if let Some(rule) = modes::registry::state_machine(match_type)
            && let Ok(mode_match) = modes::ModeMatch::new(rule)
        {
            // Every human in the shared room issues its own match request.
            // Replacing the match would erase the first member's roster and
            // score as soon as a peer joins.
            self.mode_matches.entry(room_id).or_insert(mode_match);
        }
        self.ensure_party_build_session(room_id, game.player)?;
        if let Some(room) = &selected_room
            && let Some(lobby) = self.lobby.as_ref()
        {
            lobby
                .enter_room(game.player, &game.ticket, room.id)
                .map_err(IdentityError::Store)?;
        }
        // A solo client is its own decider. Native520 waits for teammates and
        // does not solicit1203 from the decider, so commit this ready room now.
        self.game_arena_enter(game)
    }

    fn game_match_cancel(
        &self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        if matches!(game.lobby_room_return, Some(LobbyRoomReturn::Match(_))) {
            game.lobby_room_return = None;
            return Ok(vec![encoded_response(
                crate::arena_messages::encode_matching_clear(),
            )]);
        }
        let Some(room_id) = game.arena else {
            // Cancelling a queue that never allocated a room is harmless.
            return Ok(Vec::new());
        };
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        if room.members[&game.ticket].ready && game.scene_id == room.scene_id() {
            // The native match button can queue cancel after521 and before522.
            // The scene is already committed: accept its empty tail, not a leave.
            return Ok(Vec::new());
        }
        Err(IdentityError::WrongPhase)
    }

    fn room_status(&self, room_id: u64) -> u8 {
        let playing = self.rooms.ids().into_iter().any(|arena_id| {
            self.rooms
                .get(arena_id)
                .is_some_and(|room| room.lobby_room_id() == Some(room_id))
        });
        if playing {
            crate::capture_spectator::ROOM_STATUS_GAME
        } else {
            crate::capture_spectator::ROOM_STATUS_WAIT
        }
    }

    fn guid_arena(&self, guid: u64) -> Option<crate::arena::RoomId> {
        self.game_sessions
            .values()
            .filter_map(Option::as_ref)
            .find(|game| game.player.get() as u64 == guid)
            .and_then(|game| game.arena)
    }

    fn room_state_info(
        &self,
        room_id: u64,
    ) -> Result<Option<crate::capture_spectator::RoomStateInfo>, IdentityError> {
        let Some(lobby) = self.lobby.as_ref() else {
            return Ok(None);
        };
        let Some(snapshot) = lobby.snapshot(room_id).map_err(IdentityError::Store)? else {
            return Ok(None);
        };
        let members = snapshot
            .members
            .iter()
            .enumerate()
            .map(|(index, guid)| {
                let gaming = self
                    .guid_arena(*guid)
                    .and_then(|arena_id| self.rooms.get(arena_id))
                    .is_some_and(|room| room.lobby_room_id() == Some(room_id));
                crate::capture_spectator::PlayerRoomState {
                    guid: *guid,
                    ready_status: if gaming {
                        crate::capture_spectator::PLAYER_ROOM_STATUS_GAMING
                    } else if lobby
                        .is_ready(PlayerId::from_i64(*guid as i64))
                        .unwrap_or(false)
                    {
                        crate::capture_spectator::PLAYER_ROOM_STATUS_READY
                    } else {
                        crate::capture_spectator::PLAYER_ROOM_STATUS_NONE
                    },
                    seat: index as u64 + 1,
                    team: if index % 2 == 0 { 1 } else { 2 },
                }
            })
            .collect();
        Ok(Some(crate::capture_spectator::RoomStateInfo {
            room_id,
            owner_id: snapshot.owner,
            room_status: self.room_status(room_id),
            match_type: u64::from(snapshot.room.match_type),
            scene_grp_id: snapshot.room.scene_id,
            max_player_num: snapshot.room.capacity.unwrap_or(6) as u64,
            members,
            watcher_guids: snapshot.watchers,
            room_settings: snapshot.room_settings,
            ban_type_ids: snapshot.ban_type_ids,
            limit_capacity: snapshot.room.load_limit,
            party_id: 0,
        }))
    }

    fn room_reconnect_frames(&self, room_id: u64) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(state) = self.room_state_info(room_id)? else {
            return Ok(Vec::new());
        };
        Ok(vec![
            encoded_response(
                crate::capture_spectator::encode_join_room_success(&state)
                    .map_err(|_| IdentityError::Protocol)?,
            ),
            encoded_response(crate::capture_spectator::encode_room_member_status(&state)),
            encoded_response(
                crate::capture_spectator::encode_sync_room_info(
                    crate::capture_spectator::ROOM_SYNC_ON_BACK_ROOM,
                    &state,
                )
                .map_err(|_| IdentityError::Protocol)?,
            ),
        ])
    }

    fn session_ticket_for_guid(&self, guid: u64) -> Option<[u8; 32]> {
        self.game_sessions
            .iter()
            .find(|(_, game)| {
                game.as_ref()
                    .is_some_and(|game| game.player.get() as u64 == guid)
            })
            .map(|(ticket, _)| *ticket)
    }

    fn room_session_tickets(&self, room_id: u64) -> Vec<[u8; 32]> {
        let Some(lobby) = self.lobby.as_ref() else {
            return Vec::new();
        };
        let mut guids = lobby.members(room_id).unwrap_or_default();
        guids.extend(lobby.watchers(room_id).unwrap_or_default());
        guids.sort_unstable();
        guids.dedup();
        guids
            .into_iter()
            .filter_map(|guid| self.session_ticket_for_guid(guid))
            .collect()
    }

    /// Native room updates: member/watcher roster, room snapshot and status.
    /// The current request keeps its frames in the returned vector; peers get
    /// them on their own saved outbox.
    fn broadcast_room_state(
        &mut self,
        room_id: u64,
        sync_event: u64,
        current: Option<[u8; 32]>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(state) = self.room_state_info(room_id)? else {
            return Ok(Vec::new());
        };
        let bodies = vec![
            crate::capture_spectator::encode_room_member_status(&state),
            crate::capture_spectator::encode_sync_room_info(sync_event, &state)
                .map_err(|_| IdentityError::Protocol)?,
            crate::capture_spectator::encode_change_room_status(state.room_status),
        ];
        let mut output = Vec::new();
        for ticket in self.room_session_tickets(room_id) {
            let mut frames = bodies.clone();
            if let Some(player) = self
                .game_sessions
                .get(&ticket)
                .and_then(Option::as_ref)
                .map(|game| game.player)
                && let Some(admin_data) = self.admin_level_body(player)?
            {
                frames.push(admin_data);
            }
            if Some(ticket) == current {
                output.extend(frames.into_iter().map(encoded_response));
            } else {
                self.deliver(ticket, frames)?;
            }
        }
        Ok(output)
    }

    fn deliver_frames(
        &mut self,
        ticket: [u8; 32],
        frames: Vec<ClearFrame>,
    ) -> Result<(), IdentityError> {
        self.deliver(ticket, frames.into_iter().map(|frame| frame.body).collect())
    }

    fn spectator_settle_frame(&self, room_id: crate::arena::RoomId) -> Option<Vec<u8>> {
        // The 1470 body must carry the same ended capture result the settle
        // rank list already uses: winner from real captured energy, team score
        // and per-player kills/占点次数. `ModeMatch` owns that policy so the
        // spectator panel cannot disagree with the 562 settle rows.
        let settle = self.mode_matches.get(&room_id)?.capture_settle_data()?;
        crate::capture_spectator::encode_common_spectator_settle(&settle.to_string()).ok()
    }

    /// Enter one seated custom-room member into the shared arena instance.
    fn enter_custom_member(
        &mut self,
        game: &mut GameSession,
        room: &crate::lobby_rooms::LobbyRoom,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.arena.is_some() {
            return Ok(Vec::new());
        }
        let plan = if identity_football_garage::is_football_match(room.match_type, false) {
            self.football_blueprint(game.player, None)?.plan
        } else {
            match self
                .store
                .active_combat_blueprint(game.player)
                .map_err(IdentityError::Store)?
            {
                Some(index) => self.stored_plan(game.player, index)?,
                None => self.config.starter_blueprint.clone(),
            }
        };
        let plan = self.bind_combat_entry_plan(plan);
        let player = self.store.load(game.player).map_err(IdentityError::Store)?;
        let arena_id = match self.rooms.join_lobby_room(
            room,
            self.config.arena_collision_id,
            game.ticket,
            player,
            &plan,
            &self.config.combat,
        ) {
            Ok(id) => id,
            Err(error) => {
                eprintln!(
                    "custom room join rejected player={} room={} error={error:?}",
                    game.player.get(),
                    room.id
                );
                return Ok(vec![encoded_response(
                    crate::capture_spectator::encode_room_operation_failure(4832),
                )]);
            }
        };
        if room.match_type == 1201
            && self.rooms.get(arena_id).is_some_and(|arena| arena.scene_id() & 0xff == 36)
        {
            let arena = self.rooms.get_mut(arena_id).ok_or(IdentityError::WrongPhase)?;
            arena.settle_entry_spawn();
            if identity_pk_1201_scene::entry_pose(arena, game.ticket).is_none() {
                eprintln!("pk 1201 custom entry rejected: scene 36 geometry or separated supported pose unavailable");
                self.rooms.leave(arena_id, game.ticket);
                return Ok(vec![encoded_response(
                    crate::capture_spectator::encode_room_operation_failure(4832),
                )]);
            }
        }
        if let Some(rule) = modes::registry::state_machine(room.match_type)
            && let Ok(mode_match) = modes::ModeMatch::new(rule)
        {
            self.mode_matches.entry(arena_id).or_insert(mode_match);
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .enter_room(game.player, &game.ticket, room.id)
                .map_err(IdentityError::Store)?;
        }
        game.arena = Some(arena_id);
        game.scene_id = self
            .rooms
            .get(arena_id)
            .ok_or(IdentityError::WrongPhase)?
            .scene_id();
        game.phase = Phase::GameLoading;
        game.leaving_arena = false;
        game.retired_combat = None;
        game.party_editor = None;
        game.lobby_room_return = None;
        self.game_arena_enter(game)
    }

    /// Game4830 creates the original custom room before anyone enters a scene.
    fn game_create_custom_room(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected || game.arena.is_some() || game.trial.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let match_type = u16::try_from(input.u64()?).map_err(|_| IdentityError::Protocol)?;
        let max_player_num = input.u8()?;
        let requested_scene = input.u64()?;
        let setting_count = input.count()?;
        let mut room_settings = Vec::with_capacity(setting_count.min(32));
        for _ in 0..setting_count {
            let key = String::from_utf8_lossy(&input.string()?).into_owned();
            let value = String::from_utf8_lossy(&input.string()?).into_owned();
            room_settings.push((key, value));
        }
        let ban_count = input.count()?;
        let mut ban_type_ids = Vec::with_capacity(ban_count.min(128));
        for _ in 0..ban_count {
            ban_type_ids.push(input.u32()?);
        }
        input.finish()?;
        let scene_id = if match_type == 602 {
            match requested_scene {
                // No explicit map: draw the custom-room pool once and store
                // that scene on the room so every member joins the same map.
                0 => match crate::capture_maps::select(602) {
                    Some(map) => u64::from(map.scene),
                    None => {
                        return Ok(vec![encoded_response(
                            crate::capture_spectator::encode_room_operation_failure(4830),
                        )]);
                    }
                },
                scene
                    if scene <= u64::from(u16::MAX)
                        && crate::capture_maps::pool(602).contains(&(scene as u16)) =>
                {
                    scene
                }
                _ => {
                    return Ok(vec![encoded_response(
                        crate::capture_spectator::encode_room_operation_failure(4830),
                    )]);
                }
            }
        } else if match_type == 301 {
            crate::world::creative_custom_scene(requested_scene).map_or(0, u64::from)
        } else {
            requested_scene.max(u64::from(
                crate::arena_messages::private_match_scene(match_type).unwrap_or(0),
            ))
        };
        if match_type == 0 || scene_id == 0 || max_player_num == 0 {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(4830),
            )]);
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        lobby
            .leave_watcher(game.player)
            .map_err(IdentityError::Store)?;
        lobby
            .leave_room(game.player)
            .map_err(IdentityError::Store)?;
        let room = lobby
            .create_custom_room(
                game.player,
                match_type,
                max_player_num,
                scene_id,
                &room_settings,
                &ban_type_ids,
            )
            .map_err(IdentityError::Store)?;
        lobby
            .enter_room(game.player, &game.ticket, room.id)
            .map_err(IdentityError::Store)?;
        let Some(state) = self.room_state_info(room.id)? else {
            return Err(IdentityError::WrongPhase);
        };
        let mut output = vec![encoded_response(
            crate::capture_spectator::encode_join_room_success(&state)
                .map_err(|_| IdentityError::Protocol)?,
        )];
        if let Some(admin_data) = self.admin_level_body(game.player)? {
            output.push(encoded_response(admin_data));
        }
        output.extend(self.broadcast_room_state(
            room.id,
            crate::capture_spectator::ROOM_SYNC_ON_JOIN,
            Some(game.ticket),
        )?);
        Ok(output)
    }

    /// Game4832 starts every seated member in the same 602 custom room and
    /// lets the room's watchers enter the same scene without a match slot.
    fn game_start_custom_room(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        let room_id = lobby
            .member_room(game.player)
            .map_err(IdentityError::Store)?
            .ok_or(IdentityError::WrongPhase)?;
        if lobby
            .custom_room(room_id)
            .map_err(IdentityError::Store)?
            .is_none()
        {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(4832),
            )]);
        }
        let snapshot = lobby
            .snapshot(room_id)
            .map_err(IdentityError::Store)?
            .ok_or(IdentityError::WrongPhase)?;
        if snapshot.owner != game.player.get() as u64 {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(4832),
            )]);
        }
        let room = snapshot.room.clone();
        let mut output = Vec::new();
        let mut jobs = Vec::new();
        for guid in &snapshot.members {
            let ticket = if *guid == game.player.get() as u64 {
                Some(game.ticket)
            } else {
                self.session_ticket_for_guid(*guid)
            };
            if let Some(ticket) = ticket {
                jobs.push((ticket, *guid, false));
            }
        }
        for guid in &snapshot.watchers {
            let ticket = if *guid == game.player.get() as u64 {
                Some(game.ticket)
            } else {
                self.session_ticket_for_guid(*guid)
            };
            if let Some(ticket) = ticket {
                jobs.push((ticket, *guid, true));
            }
        }
        for (ticket, _guid, watcher) in jobs {
            if ticket == game.ticket {
                let frames = if watcher {
                    self.enter_lobby_spectator(game, room_id)?
                } else {
                    self.enter_custom_member(game, &room)?
                };
                output.extend(frames);
                continue;
            }
            let Some(mut session) = self.game_sessions.get_mut(&ticket).and_then(Option::take)
            else {
                continue;
            };
            let result = if watcher {
                self.enter_lobby_spectator(&mut session, room_id)
            } else {
                self.enter_custom_member(&mut session, &room)
            };
            if let Some(slot) = self.game_sessions.get_mut(&ticket) {
                *slot = Some(session);
            }
            match result {
                Ok(frames) => self.deliver_frames(ticket, frames)?,
                Err(error) => return Err(error),
            }
        }
        output.extend(self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_ENTER_COMBAT_SCENE,
            Some(game.ticket),
        )?);
        Ok(output)
    }

    fn game_room_ready(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let ready = input.u8()?;
        input.finish()?;
        if ready > 1 {
            return Err(IdentityError::Protocol);
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        let Some(room_id) = lobby
            .member_room(game.player)
            .map_err(IdentityError::Store)?
        else {
            return Err(IdentityError::WrongPhase);
        };
        lobby
            .set_ready(game.player, ready == 1)
            .map_err(IdentityError::Store)?;
        self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_UPDATE,
            Some(game.ticket),
        )
    }

    fn game_room_switch_seat(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let seat = input.u64()?;
        input.finish()?;
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        let Some(room_id) = lobby
            .member_room(game.player)
            .map_err(IdentityError::Store)?
        else {
            return Err(IdentityError::WrongPhase);
        };
        lobby
            .set_seat(game.player, seat)
            .map_err(IdentityError::Store)?;
        self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_UPDATE,
            Some(game.ticket),
        )
    }

    fn game_leave_room(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let room_id = if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .member_room(game.player)
                .map_err(IdentityError::Store)?
                .or(lobby
                    .watcher_room(game.player)
                    .map_err(IdentityError::Store)?)
        } else {
            None
        };
        let was_spectator = self.capture_spectators.remove(&game.ticket).is_some();
        let mut output = Vec::new();
        if was_spectator {
            output.push(encoded_response(crate::arena_messages::observe_end()));
            output.push(encoded_response(
                crate::capture_spectator::encode_set_is_spectator(false),
            ));
        }
        if game.arena.is_some() {
            output.extend(self.game_scene_leave(game, &[])?);
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .leave_watcher(game.player)
                .map_err(IdentityError::Store)?;
            lobby
                .leave_room(game.player)
                .map_err(IdentityError::Store)?;
        }
        output.push(encoded_response(
            crate::capture_spectator::encode_room_left(),
        ));
        if let Some(room_id) = room_id {
            output.extend(self.broadcast_room_state(
                room_id,
                crate::capture_spectator::ROOM_SYNC_ON_BACK_TO_LOBBY,
                Some(game.ticket),
            )?);
        }
        Ok(output)
    }

    /// Game4835 asks the lobby for one room's stock join/search panel data.
    /// Reuse the same room_state_info snapshot as Game4830/4831.
    fn game_query_room_info(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected
            || game.trial.is_some()
            || (game.arena.is_some() && !self.is_social_lobby(game))
        {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let room_id = input.u64()?;
        input.finish()?;
        let Some(state) = self.room_state_info(room_id)? else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_query_room_fail(),
            )]);
        };
        Ok(vec![encoded_response(
            crate::capture_spectator::encode_query_room_result(&state)
                .map_err(|_| IdentityError::Protocol)?,
        )])
    }

    /// Game5220 is the original room-panel watch seat. `to_watcher=1` moves
    /// this player out of the member roster and into the shared arena as a
    /// spectator; `to_watcher=0` leaves the spectator scene.
    fn game_switch_watcher(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let to_watcher = input.u8()?;
        let target_seat = input.u32()?;
        input.finish()?;
        if to_watcher > 1 {
            return Err(IdentityError::Protocol);
        }
        let current_arena_room = game.arena.and_then(|arena_id| {
            self.rooms
                .get(arena_id)
                .and_then(crate::arena::ArenaRoom::lobby_room_id)
        });
        let current_room = if let Some(lobby) = self.lobby.as_ref() {
            current_arena_room
                .or(lobby
                    .member_room(game.player)
                    .map_err(IdentityError::Store)?)
                .or(lobby
                    .watcher_room(game.player)
                    .map_err(IdentityError::Store)?)
        } else {
            current_arena_room
        };
        if to_watcher == 0 {
            if self.capture_spectators.get(&game.ticket).is_some() {
                return self.leave_room_spectator(game, true);
            }
            let Some(room_id) = current_room else {
                return Ok(vec![encoded_response(
                    crate::capture_spectator::encode_room_left(),
                )]);
            };
            let Some(lobby) = self.lobby.as_ref() else {
                return Err(IdentityError::WrongPhase);
            };
            lobby
                .enter_room(game.player, &game.ticket, room_id)
                .map_err(IdentityError::Store)?;
            lobby
                .leave_watcher(game.player)
                .map_err(IdentityError::Store)?;
            if target_seat > 0 {
                lobby
                    .set_seat(game.player, u64::from(target_seat - 1))
                    .map_err(IdentityError::Store)?;
            }
            let mut output = if let Some(state) = self.room_state_info(room_id)? {
                vec![encoded_response(
                    crate::capture_spectator::encode_join_room_success(&state)
                        .map_err(|_| IdentityError::Protocol)?,
                )]
            } else {
                Vec::new()
            };
            output.extend(self.broadcast_room_state(
                room_id,
                crate::capture_spectator::ROOM_SYNC_ON_BACK_ROOM,
                Some(game.ticket),
            )?);
            return Ok(output);
        }
        if self.capture_spectators.get(&game.ticket).is_some() {
            return Ok(Vec::new());
        }
        let Some(room_id) = current_room else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(2903),
            )]);
        };
        if game.arena.is_some() {
            let mut output = Vec::new();
            if let Some(arena_id) = game.arena.take() {
                output.extend(self.leave_arena_services(game.player.get() as u64, arena_id)?);
                let recipients = self.rooms.leave(arena_id, game.ticket);
                let body = crate::arena_messages::delete_entity(game.player.get() as u64);
                for ticket in recipients {
                    self.deliver(ticket, vec![body.clone()])?;
                }
                self.reconcile_room_bots(arena_id, None)?;
            }
            let mut frames = self.enter_lobby_spectator(game, room_id)?;
            frames.extend(self.broadcast_room_state(
                room_id,
                crate::capture_spectator::ROOM_SYNC_ON_UPDATE,
                Some(game.ticket),
            )?);
            output.append(&mut frames);
            return Ok(output);
        }
        let waiting_has_members = self.lobby.as_ref().is_some_and(|lobby| {
            lobby
                .members(room_id)
                .is_ok_and(|members| members.iter().any(|guid| *guid != game.player.get() as u64))
        });
        if waiting_has_members {
            if let Some(lobby) = self.lobby.as_ref() {
                lobby
                    .enter_watcher(game.player, room_id)
                    .map_err(IdentityError::Store)?;
            }
            return self.broadcast_room_state(
                room_id,
                crate::capture_spectator::ROOM_SYNC_ON_UPDATE,
                Some(game.ticket),
            );
        };
        let mut frames = self.enter_lobby_spectator(game, room_id)?;
        frames.extend(self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_UPDATE,
            Some(game.ticket),
        )?);
        Ok(frames)
    }

    fn enter_lobby_spectator(
        &mut self,
        game: &mut GameSession,
        room_id: u64,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.arena.is_some() || game.trial.is_some() {
            return Ok(Vec::new());
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Err(IdentityError::WrongPhase);
        };
        let Some(room) = lobby.room_lookup(room_id).map_err(IdentityError::Store)? else {
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_room_operation_failure(2903),
            )]);
        };
        let player = self.store.load(game.player).map_err(IdentityError::Store)?;
        let plan = self.config.starter_blueprint.clone();
        let mut seat_room = room.clone();
        // A watch seat never consumes a playing slot.
        seat_room.capacity = None;
        let existing_arena = self.rooms.ids().into_iter().find(|arena_id| {
            self.rooms.get(*arena_id).is_some_and(|arena| {
                arena.lobby_room_id == Some(room.id) && arena.match_type == room.match_type
            })
        });
        let bumped = existing_arena.filter(|arena_id| {
            self.rooms.get_mut(*arena_id).is_some_and(|arena| {
                if arena.capacity == usize::MAX {
                    false
                } else {
                    arena.capacity += 1;
                    true
                }
            })
        });
        let joined = self.rooms.join_lobby_room(
            &seat_room,
            self.config.arena_collision_id,
            game.ticket,
            player,
            &plan,
            &self.config.combat,
        );
        if let Some(arena_id) = bumped {
            if let Some(arena) = self.rooms.get_mut(arena_id) {
                arena.capacity = arena.capacity.saturating_sub(1);
            }
        }
        let arena_id = match joined {
            Ok(id) => id,
            Err(error) => {
                eprintln!(
                    "room spectator join rejected player={} room={} error={error:?}",
                    game.player.get(),
                    room.id
                );
                return Ok(vec![encoded_response(
                    crate::capture_spectator::encode_room_operation_failure(2903),
                )]);
            }
        };
        {
            let room = self
                .rooms
                .get_mut(arena_id)
                .ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            member.ready = true;
            member.participation = crate::arena::Participation::Observing(0);
        }
        if let Some(rule) = modes::registry::state_machine(room.match_type)
            && let Ok(mode_match) = modes::ModeMatch::new(rule)
        {
            self.mode_matches.entry(arena_id).or_insert(mode_match);
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .enter_watcher(game.player, room.id)
                .map_err(IdentityError::Store)?;
        }
        self.capture_spectators.insert(game.ticket, arena_id, 0);
        game.arena = Some(arena_id);
        game.scene_id = self
            .rooms
            .get(arena_id)
            .ok_or(IdentityError::WrongPhase)?
            .scene_id();
        game.phase = Phase::GameLoading;
        game.leaving_arena = false;
        game.retired_combat = None;
        game.party_editor = None;
        self.spectator_entry_frames(game)
    }

    fn spectator_entry_frames(
        &mut self,
        game: &GameSession,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let arena_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let entry = self
            .rooms
            .get_mut(arena_id)
            .ok_or(IdentityError::WrongPhase)?
            .entry_frames(game.ticket, unix_millis()?, None)
            .map_err(|_| IdentityError::Protocol)?;
        // Game207 is the local player identity, not a combat tank. Keep it for
        // loading, aim/threat components and the native spectator camera arm;
        // the watch seat suppresses only its own Game1000 tank/score.
        let mut output = vec![
            encoded_response(crate::arena_messages::encode_matching_start(
                self.rooms
                    .get(arena_id)
                    .ok_or(IdentityError::WrongPhase)?
                    .client_match_type(),
            )),
            encoded_response(crate::arena_messages::encode_matching_ready()),
            response(522, Vec::new())?,
        ];
        output.extend(entry.into_iter().map(encoded_response));
        Ok(output)
    }

    fn leave_room_spectator(
        &mut self,
        game: &mut GameSession,
        reseat: bool,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let entry = self.capture_spectators.remove(&game.ticket);
        let mut output = vec![
            encoded_response(crate::arena_messages::observe_end()),
            encoded_response(crate::capture_spectator::encode_set_is_spectator(false)),
        ];
        let room_id = entry
            .and_then(|entry| {
                self.rooms
                    .get(entry.room_id)
                    .and_then(crate::arena::ArenaRoom::lobby_room_id)
            })
            .or_else(|| {
                self.lobby
                    .as_ref()
                    .and_then(|lobby| lobby.watcher_room(game.player).ok().flatten())
            });
        if game.arena.is_some() {
            if reseat {
                game.lobby_room_return = room_id.map(LobbyRoomReturn::Spectator);
            }
            output.extend(self.game_scene_leave(game, &[])?);
        } else if reseat {
            if let Some(lobby) = self.lobby.as_ref() {
                if let Some(room_id) = room_id {
                    lobby
                        .enter_room(game.player, &game.ticket, room_id)
                        .map_err(IdentityError::Store)?;
                    lobby
                        .leave_watcher(game.player)
                        .map_err(IdentityError::Store)?;
                    if let Some(state) = self.room_state_info(room_id)? {
                        output.push(encoded_response(
                            crate::capture_spectator::encode_join_room_success(&state)
                                .map_err(|_| IdentityError::Protocol)?,
                        ));
                    }
                    output.extend(self.broadcast_room_state(
                        room_id,
                        crate::capture_spectator::ROOM_SYNC_ON_BACK_ROOM,
                        Some(game.ticket),
                    )?);
                } else {
                    lobby
                        .leave_watcher(game.player)
                        .map_err(IdentityError::Store)?;
                }
            }
        } else if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .leave_watcher(game.player)
                .map_err(IdentityError::Store)?;
        }
        if !reseat {
            output.push(encoded_response(
                crate::capture_spectator::encode_room_left(),
            ));
        }
        Ok(output)
    }

    fn game_match_ready(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let is_ready = input.u8()?;
        input.finish()?;
        if is_ready > 1 {
            return Err(IdentityError::Protocol);
        }
        let room = self
            .rooms
            .get(game.arena.ok_or(IdentityError::WrongPhase)?)
            .ok_or(IdentityError::WrongPhase)?;
        if room.members[&game.ticket].ready && game.scene_id == room.scene_id() {
            return Ok(Vec::new());
        }
        Err(IdentityError::WrongPhase)
    }

    fn game_arena_enter(
        &mut self,
        game: &mut GameSession,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let starter_skill_marker = self.arena_starter_skill_marker(game.player, room_id)?;
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let member = room
            .members
            .get(&game.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        if member.ready {
            return Ok(Vec::new());
        }
        if crate::arena_infinite::is_infinite_arena(room.match_type()) {
            self.reconcile_room_bots(room_id, None)?;
        }
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let capture_room = matches!(room.match_type, 600 | 602 | 603 | 604)
            && !self.capture_spectators.contains(&game.ticket);
        let player_guid = game.player.get() as u64;
        if capture_room {
            if let Some(mode) = self.mode_matches.get_mut(&room_id) {
                mode.reserve_capture_seat(player_guid);
            }
        }
        self.rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?
            .settle_entry_spawn();
        let pk_scene = self.rooms.get(room_id).is_some_and(|room| {
            room.match_type() == 1201 && room.scene_id() & 0xff == 36
        });
        let player_pose = if pk_scene {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            Some(identity_pk_1201_scene::entry_pose(room, game.ticket).ok_or_else(|| {
                eprintln!("pk 1201 entry rejected: scene 36 geometry or separated supported pose unavailable");
                IdentityError::WrongPhase
            })?)
        } else {
            capture_room
                .then(|| self.capture_owner_pose(room_id, player_guid))
                .flatten()
        };
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let experimental_pose = self.native_physics_qa
            .and_then(|qa| qa.training_spawn_pose(game.player, room));
        let member = room
            .members
            .get_mut(&game.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        member.ready = true;
        if pk_scene {
            if let Some((position, rotation)) = player_pose {
                member.snapshot.pos = position;
                member.snapshot.rotation = rotation;
                member.snapshot.velocity = [0.0; 3];
                member.snapshot.angular_velocity = [0.0; 3];
                member.snapshot.grounded = 0;
                member.snapshot.in_contact = 0;
                member.last_relayed_physics_frame = None;
            }
        } else if let Some((position, rotation)) = experimental_pose {
            member.snapshot.pos = position;
            member.snapshot.rotation = rotation;
        }
        let frames = room
            .entry_frames_with_player_pose(
                game.ticket,
                unix_millis()?,
                starter_skill_marker,
                player_pose.or(experimental_pose),
            )
            .map_err(|_| IdentityError::Protocol)?;
        let mut frames = frames;
        if let Some(member) = room.members.get(&game.ticket) {
            frames.extend(crate::arena::combat::shield_spawn_frames(
                player_guid,
                &member.plan,
            ));
        }
        game.scene_id = room.scene_id();
        game.phase = Phase::GameLoading;
        let mut output = vec![
            encoded_response(crate::arena_messages::encode_matching_start(
                room.client_match_type(),
            )),
            encoded_response(crate::arena_messages::encode_matching_ready()),
            response(522, Vec::new())?,
        ];
        output.extend(frames.into_iter().map(encoded_response));
        Ok(output)
    }

    fn game_arena_scene_ready(
        &mut self,
        game: &GameSession,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        if self.capture_spectators.contains(&game.ticket) {
            return self.spectator_scene_ready(game);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let player_guid = game.player.get() as u64;
        let match_type = self
            .rooms
            .get(room_id)
            .map(|room| room.match_type)
            .ok_or(IdentityError::WrongPhase)?;
        let capture_room = matches!(match_type, 600 | 602 | 603 | 604);
        if capture_room {
            if let Some(mode) = self.mode_matches.get_mut(&room_id) {
                mode.join(player_guid);
            }
        }
        // Match request already loads the map, but lobby joins and reconnects
        // can reach this ACK first. An existing room session is never replaced.
        self.ensure_party_build_session(room_id, game.player)?;
        // 600/604 always enter on the team's own private-server spawn
        // platform. The same helper drives revive, so entry and respawn cannot
        // drift between the two halves.
        // An already-entered member is re-ACKing (scene reload/reconnect); keep
        // its authoritative pose instead of teleporting it to the spawn.
        let first_entry = self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .is_some_and(|member| !member.entered);
        let capture_spawn = first_entry
            .then(|| self.capture_owner_pose(room_id, player_guid))
            .flatten();
        let capture_death = capture_room
            .then(|| {
                self.mode_matches
                    .get(&room_id)?
                    .capture_death_state(player_guid)
            })
            .flatten();
        let capture_selection = if capture_room && first_entry {
            let now = unix_millis()? as f64 / 1000.0;
            let mode = self.mode_matches.get(&room_id);
            let preparing = matches!(match_type, 600 | 602 | 604)
                && mode.is_some_and(|mode| !mode.is_started() || mode.is_preparing_capture());
            let deadline = mode
                .and_then(modes::ModeMatch::capture_prepare_deadline)
                .unwrap_or(now + CAPTURE_SELECTION_SECONDS);
            Some((deadline, preparing))
        } else {
            None
        };
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let member = room
            .members
            .get_mut(&game.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        if let Some((position, rotation)) = capture_spawn {
            member.snapshot.pos = position;
            member.snapshot.rotation = rotation;
            member.snapshot.velocity = [0.0; 3];
            member.snapshot.angular_velocity = [0.0; 3];
            member.snapshot.grounded = 0;
            member.snapshot.in_contact = 0;
        }
        member.entered = true;
        if let Some((deadline, preparing)) = capture_selection {
            member.participation = crate::arena::Participation::Choosing;
            member.capture_selection_deadline = Some(deadline);
            member.capture_selection_preparing = preparing;
        }
        // Scene entry rebuilds the member's tank from the stored plan, so a
        // previous Game3027 dismantle no longer hides it.
        member.dismantled = false;
        // A killed tank may have had its core removed from the live damage
        // plan. Recreate the current life's complete body before replaying the
        // death event, while leaving authoritative health and next spawn alone.
        let entry_plan = if capture_death.is_some() {
            &member.repair_plan
        } else {
            &member.plan
        };
        let mut output = vec![
            crate::trial_messages::encode_combat_garage_mode(crate::blueprints::garage_mode(
                entry_plan.id,
            )),
            crate::arena_messages::selected_blueprint(entry_plan.id),
            crate::arena_messages::update_tank_plan(
                player_guid,
                entry_plan,
                crate::arena_messages::plan_mass(&self.config.combat, entry_plan),
                crate::trial_messages::TankUpdateSource::Init3,
                &self.config.combat,
                crate::blueprints::garage_mode(entry_plan.id),
            )
            .map_err(|_| IdentityError::Protocol)?,
        ];
        let mut newcomer = crate::arena_messages::remote_tank(member, &self.config.combat)
            .map_err(|_| IdentityError::Protocol)?;
        // 208 only hands the viewers a position at frame 0. Without the full
        // pose (110) a peer that rejoins keeps its remote body on the entry
        // frame, so the member it just re-created appears parked at the spawn
        // point until the next 1028 arrives.
        newcomer.push(crate::arena_messages::physics_full(
            member.player.id.get() as u64,
            &member.snapshot,
        ));
        // Provide the owner with the room's initial pose on arena entry.
        output.push(crate::arena_messages::physics_full(
            game.player.get() as u64,
            &member.snapshot,
        ));
        // The room owns the persisted creative map. Every scene ACK replays the
        // full block list, so a newcomer receives the same map the room started
        // with and a re-entering member restores it after a client reload.
        if let Some(session) = room.party_build.as_ref() {
            for block in session.blocks() {
                output.push(crate::arena_messages::create_build_block(
                    block.guid,
                    block.coord,
                    block.rotation,
                    block.block_type,
                    block.owner,
                ));
            }
        }
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| {
                **ticket != game.ticket
                    && member.entered
                    // A dead capture participant can observe while retaining
                    // their own tank. Only a separate room-watch seat lacks a
                    // combat entity; other modes keep their existing filter.
                    && (!matches!(
                        member.participation,
                        crate::arena::Participation::Observing(_)
                    ) || (capture_room && !self.capture_spectators.contains(*ticket)))
            })
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in &recipients {
            if room.members[ticket].dismantled {
                continue;
            }
            let peer = &room.members[ticket];
            let peer_guid = peer.player.id.get() as u64;
            let death = capture_room
                .then(|| {
                    self.mode_matches
                        .get(&room_id)?
                        .capture_death_state(peer_guid)
                })
                .flatten();
            output.extend(Self::remote_peer_entry_frames(
                peer,
                &self.config.combat,
                death,
            )?);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        let name = room.members[&game.ticket].player.name.clone();
        if first_entry {
            for ticket in &recipients {
                self.deliver(*ticket, newcomer.clone())?;
            }
            for ticket in self.capture_spectators.tickets_for_room(room_id) {
                if ticket != game.ticket {
                    self.deliver(ticket, newcomer.clone())?;
                }
            }
        }
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if let Some(rules) = room.infinite.as_mut() {
                rules.add_member(guid, guid, name);
            }
        }
        // Robot birth 540 and its 1000 update precede the local simulation
        // toggle. A reconnect receives the same entries plus 110/108 so remote
        // tanks exist before client physics starts.
        output.extend(self.reconcile_room_bots(room_id, Some(game.ticket))?);
        // After the scene ACK and tank update, allow local wheel simulation
        // for the player who can drive. The encoder maps that to the wire flag.
        let can_drive = !capture_room
            || (capture_death.is_none()
                && self.rooms.get(room_id).is_some_and(|room| {
                    !matches!(
                        room.members[&game.ticket].participation,
                        crate::arena::Participation::Observing(_)
                    )
                }));
        output.push(crate::arena_messages::toggle_simulate(0, can_drive));
        // Release the hero's kinematic lock when this player can drive.
        let release_frame = self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .map_or(0, |member| member.snapshot.frame_cnt);
        if can_drive {
            output.push(crate::arena_messages::client_kinematic(release_frame, 0));
        }
        // Infinite-arena rules start on the first entered human after its
        // robots are registered. Later humans retire the bots immediately.
        let arena_frames = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            match room.infinite.as_mut() {
                Some(rules) => {
                    let tick = if rules.phase() == crate::arena_infinite::ArenaPhase::Prepare {
                        rules
                            .start(unix_millis()? as f64 / 1000.0)
                            .map_err(|_| IdentityError::Protocol)?
                    } else {
                        rules.rejoin_frames(guid, unix_millis()? as f64 / 1000.0)
                    };
                    Some(Self::split_arena_frames(
                        room,
                        tick.frames,
                        Some(game.ticket),
                    ))
                }
                None => None,
            }
        };
        if let Some((arena_own, arena_other)) = arena_frames {
            output.extend(arena_own);
            for (ticket, frames) in arena_other {
                self.deliver(ticket, frames)?;
            }
        }
        let now = unix_millis()? as f64 / 1000.0;
        let tower_position = self
            .rooms
            .get(room_id)
            .map(|room| room.mode_anchor())
            .ok_or(IdentityError::WrongPhase)?;
        // Native repair-kit entities exist only in the capture rooms.
        // Game1299/1332 go to the entering client; the room owns their GUIDs
        // and status for every later bot/human consumption.
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.ensure_repair_kits(now);
            output.extend(room.repair_kit_entry_frames(now));
            output.extend(identity_guide_3604010::entry_frames(room));
            output.extend(identity_cluster_tracker::entry_frames(room));
            output.extend(self.bombardments.entry_frames(room_id, room.scene_id()));
            let copy_now = Instant::now();
            output.extend(identity_detector_dispatch::flight_entry_frames(room));
            output.extend(identity_detector_dispatch::detector_entry_frames(room, game.player.get() as u64, now));
            output.extend(room.phantom_decoys.entry_frames(room, copy_now));
            output.extend(room.copy_tanks.snapshot(room, &self.config.combat, game.ticket, copy_now));
            output.extend(room.copy_tanks.active_buff_frames(room, Some(game.ticket), copy_now));
        }
        output.extend(self.balloon_replay_frames(room_id, Instant::now()));
        // A missile still in flight is replayed for a mid-match observer.
        // For 4060, Game377 itself creates the observer entity; 1037 is only
        // the launcher's creation and must not create the same entity twice.
        let in_flight: Vec<(AoiMissile, u32)> = self
            .aoi_missiles
            .get(&room_id)
            .map(|missiles| {
                let room = self.rooms.get(room_id);
                missiles
                    .replay
                    .values()
                    .filter(|missile| missile.owner != guid)
                    .map(|missile| {
                        let skin_type = room
                            .and_then(|room| {
                                room.members
                                    .values()
                                    .find(|member| member.player.id.get() as u64 == missile.owner)
                            })
                            .map_or(0, |member| {
                                crate::arena_skills::block_skin_type(&member.plan, missile.launcher)
                            });
                        (missile.clone(), skin_type)
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (missile, skin_type) in in_flight {
            if !crate::arena::combat::missile_action::is_player_guided(missile.weapon) {
                output.push(crate::arena_messages::missile_fire(
                    missile.owner,
                    missile.bullet_id,
                    missile.launcher,
                    missile.weapon,
                    &missile.action,
                    missile.pos,
                    missile.rot,
                    &missile.action_obj,
                ).map_err(|_| IdentityError::Protocol)?);
            }
            let wire_weapon = if crate::arena::combat::missile_action::is_player_guided(missile.weapon) {
                crate::arena::combat::missile_action::reported_weapon_type(&missile.action_obj)
                    .ok_or(IdentityError::Protocol)?
            } else {
                missile.weapon
            };
            output.push(
                crate::arena_messages::missile_enter_aoi(
                    missile.owner,
                    missile.bullet_id,
                    missile.launcher,
                    wire_weapon,
                    &missile.action_obj,
                    missile.pos,
                    missile.rot,
                    skin_type,
                    self.config.arena_collision_id,
                )
                .map_err(|_| IdentityError::Protocol)?,
            );
        }
        let mode_tick = self.mode_matches.get_mut(&room_id).map(|mode| {
            mode.join(guid);
            if !mode.is_started() {
                mode.start(now, tower_position)
            } else {
                mode.rejoin(guid, tower_position)
            }
        });
        self.sync_football_combat_roster(room_id);
        if let Some(tick) = mode_tick {
            let (mode_own, mode_other) = {
                let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
                Self::split_arena_frames(room, tick.frames, Some(game.ticket))
            };
            output.extend(mode_own);
            for (ticket, frames) in mode_other {
                self.deliver(ticket, frames)?;
            }
        }
        if let Some(room) = self.rooms.get(room_id) {
            output.extend(
                room.gravity_guns
                    .snapshot_target_frames()
                    .into_iter()
                    .map(|frame| frame.body),
            );
            output.extend(room.magnets.snapshot_frames().into_iter().map(|frame| frame.body));
        }
        if let Some(deadline) = self
            .mode_matches
            .get(&room_id)
            .and_then(modes::ModeMatch::capture_prepare_deadline)
            && let Some(member) = self
                .rooms
                .get_mut(room_id)
                .and_then(|room| room.members.get_mut(&game.ticket))
            && member.capture_selection_preparing
        {
            member.capture_selection_deadline = Some(deadline);
        }
        // 600/604 preparation gates: create once on the first prepare ACK,
        // replay Game1306 for late joiners and reconnects, and never send them
        // after the preparation window has closed.
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture)
        {
            let (created, frames) = {
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                let poses = Self::capture_barrier_poses(room)?;
                let created = room.ensure_prepare_barriers(&poses);
                (created, room.prepare_barrier_frames())
            };
            if !frames.is_empty() {
                output.extend(frames.iter().cloned());
                if created {
                    let recipients: Vec<_> = self
                        .rooms
                        .get(room_id)
                        .map(|room| {
                            room.members
                                .iter()
                                .filter(|(ticket, member)| {
                                    **ticket != game.ticket && member.entered
                                })
                                .map(|(ticket, _)| *ticket)
                                .collect()
                        })
                        .unwrap_or_default();
                    for ticket in recipients {
                        self.deliver(ticket, frames.clone())?;
                    }
                }
            }
        }
        let team_frames = self.team_init_frames(room_id, game.ticket)?;
        if !team_frames.is_empty() {
            output.extend(team_frames);
            let recipients: Vec<_> = self
                .rooms
                .get(room_id)
                .map(|room| {
                    room.members
                        .iter()
                        .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                        .map(|(ticket, _)| *ticket)
                        .collect()
                })
                .unwrap_or_default();
            for ticket in recipients {
                let frames = self.team_init_frames(room_id, ticket)?;
                self.deliver(ticket, frames)?;
            }
        }
        if capture_room {
            let local_team = self
                .mode_matches
                .get(&room_id)
                .and_then(|mode| mode.participant_team(player_guid));
            output.extend(self.capture_revive_frames(room_id, local_team)?);
        }
        if capture_room {
            let member = self
                .rooms
                .get(room_id)
                .and_then(|room| room.members.get(&game.ticket))
                .ok_or(IdentityError::WrongPhase)?;
            let participation = member.participation;
            let finish_time = member
                .capture_selection_deadline
                .or_else(|| capture_death.map(|(_, deadline)| deadline));
            if !first_entry && let Some((source, deadline)) = capture_death {
                let now = unix_millis()? as f64 / 1000.0;
                output.push(crate::arena_infinite::encode_tank_hero_die(
                    source,
                    (deadline - now).max(0.0) as f32,
                ));
            }
            if participation == crate::arena::Participation::Choosing
                && let Some(finish_time) = finish_time
            {
                output.push(crate::arena_messages::select_combat_blueprint(
                    &[17, 4, 1, 18, 10, 5],
                    finish_time,
                ));
            } else if !first_entry
                && let crate::arena::Participation::Observing(previous) = participation
            {
                let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
                let targets =
                    Self::observe_targets(room, player_guid, self.mode_matches.get(&room_id));
                if let Some((target, name)) = targets
                    .iter()
                    .find(|entry| entry.0 == previous)
                    .or_else(|| targets.first())
                {
                    let target = *target;
                    let name = name.clone();
                    self.rooms
                        .get_mut(room_id)
                        .unwrap()
                        .members
                        .get_mut(&game.ticket)
                        .unwrap()
                        .participation = crate::arena::Participation::Observing(target);
                    output.push(crate::arena_messages::observe_start());
                    output.push(
                        crate::arena_messages::observe_target(target, &name)
                            .map_err(|_| IdentityError::Protocol)?,
                    );
                }
            }
        } else if first_entry
            && self
                .rooms
                .get(room_id)
                .is_some_and(|room| room.match_type() == 700)
        {
            output.push(crate::arena_messages::select_combat_blueprint(
                &[17, 4, 1, 18, 10, 5],
                0.0,
            ));
        }
        if let Some(party_id) = game.party_editor
            && let Some(record) = self.load_party_record(party_id)?
        {
            output.push(
                crate::party_messages::encode_circuit_detail(&record)
                    .map_err(|_| IdentityError::Protocol)?,
            );
            output.push(crate::party_messages::encode_sync_circuit_blocks(
                &record.blocks,
            ));
            output.push(
                crate::party_messages::encode_sync_editor_items(&record.items)
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        // Entry combat state: 323 Buff ids, 371 ultimate readiness per tank,
        // and this member's own still-running 392 force windows. The ACK
        // response shape stays as it is; the snapshot is delivered on the next
        // room tick (the session is taken out of `game_sessions` here).
        self.entry_state_pending.insert((room_id, game.ticket));
        Ok(output)
    }

    fn remote_peer_entry_frames(
        peer: &crate::arena::ArenaMember,
        combat: &crate::arena::combat::CombatCatalog,
        death: Option<(crate::arena_infinite::DamageSource, f64)>,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let guid = peer.player.id.get() as u64;
        let mut frames = crate::arena_messages::remote_tank(peer, combat)
            .map_err(|_| IdentityError::Protocol)?;
        if death.is_some() {
            // Restore the full current body before replaying death; the live
            // plan can be missing its destroyed core, while the next normal
            // revive assumes the remote entity already exists.
            frames[1] = crate::arena_messages::update_tank_plan(
                guid,
                &peer.repair_plan,
                crate::arena_messages::plan_mass(combat, &peer.repair_plan),
                crate::trial_messages::TankUpdateSource::Init3,
                combat,
                crate::blueprints::garage_mode(peer.repair_plan.id),
            )
            .map_err(|_| IdentityError::Protocol)?;
        }
        frames.push(crate::arena_messages::physics_full(guid, &peer.snapshot));
        // Official s4 entry sync: each 7020 block gets `enable=1,status=1.0`,
        // each 3307010 block `enable=0,status=0.0` until its shared energy
        // regenerates. Without this the client's `on_all_models_loaded`
        // leaves ordinary shield colliders disabled.
        frames.extend(crate::arena::combat::shield_spawn_frames(guid, &peer.plan));
        if let Some((source, _)) = death {
            frames.push(crate::arena_infinite::encode_tank_die(guid, source));
        }
        Ok(frames)
    }

    /// Native room-watch scene ACK. No local tank is created; the client gets
    /// the arena entities, the capture HUD, and the `is_spectate=1` panel.
    fn spectator_scene_ready(&mut self, game: &GameSession) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            member.ready = true;
            member.entered = true;
            member.dismantled = false;
            if !matches!(
                member.participation,
                crate::arena::Participation::Observing(_)
            ) {
                member.participation = crate::arena::Participation::Observing(0);
            }
        }
        let mut output = Vec::new();
        {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let capture_room = matches!(room.match_type(), 600 | 602 | 603 | 604);
            for (ticket, member) in &room.members {
                if *ticket == game.ticket
                    || !member.entered
                    || member.dismantled
                    || if capture_room {
                        self.capture_spectators.contains(ticket)
                    } else {
                        member.participation != crate::arena::Participation::Combat
                    }
                {
                    continue;
                }
                let death = capture_room
                    .then(|| {
                        self.mode_matches
                            .get(&room_id)?
                            .capture_death_state(member.player.id.get() as u64)
                    })
                    .flatten();
                output.extend(Self::remote_peer_entry_frames(
                    member,
                    &self.config.combat,
                    death,
                )?);
            }
        }
        output.extend(self.reconcile_room_bots(room_id, Some(game.ticket))?);
        let now = unix_millis()? as f64 / 1000.0;
        let tower_position = self
            .rooms
            .get(room_id)
            .map(|room| room.mode_anchor())
            .ok_or(IdentityError::WrongPhase)?;
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.ensure_repair_kits(now);
            output.extend(room.repair_kit_entry_frames(now));
            output.extend(identity_guide_3604010::entry_frames(room));
            output.extend(identity_cluster_tracker::entry_frames(room));
            output.extend(self.bombardments.entry_frames(room_id, room.scene_id()));
            let copy_now = Instant::now();
            output.extend(identity_detector_dispatch::flight_entry_frames(room));
            output.extend(identity_detector_dispatch::detector_entry_frames(room, game.player.get() as u64, now));
            output.extend(room.phantom_decoys.entry_frames(room, copy_now));
            output.extend(room.copy_tanks.snapshot(room, &self.config.combat, game.ticket, copy_now));
            output.extend(room.copy_tanks.active_buff_frames(room, Some(game.ticket), copy_now));
        }
        output.extend(self.balloon_replay_frames(room_id, Instant::now()));
        // Stock client loading gate: `tank_update.all_model_loaded` hides the
        // loading panel only for `tank_ent is entity.tank_hero`, and
        // `block_mgr._remove_loading_block` emits `all_models_loaded` for the
        // same entity. Game207 already created that local hero, so it needs one
        // real Game1000 tank update to reach the native 100%. The watch seat is
        // not a combat vehicle: the blocks are cleared with a follow-up empty
        // plan in the same batch, leaving an empty hero entity for the native
        // return-camera path without a drivable or score-bearing tank.
        let (local_guid, local_plan) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            (member.player.id.get() as u64, member.plan.clone())
        };
        let local_mass = crate::arena_messages::plan_mass(&self.config.combat, &local_plan);
        output.push(
            crate::arena_messages::update_tank_plan(
                local_guid,
                &local_plan,
                local_mass,
                crate::trial_messages::TankUpdateSource::Init3,
                &self.config.combat,
                crate::blueprints::garage_mode(local_plan.id),
            )
            .map_err(|_| IdentityError::Protocol)?,
        );
        let mut empty_plan = local_plan.clone();
        empty_plan.plan.clear();
        empty_plan.painting_plans.clear();
        empty_plan.skill_plan.clear();
        empty_plan.skin_plans.clear();
        empty_plan.decal_plans.clear();
        empty_plan.trumpet_plans.clear();
        output.push(
            crate::arena_messages::update_tank_plan(
                local_guid,
                &empty_plan,
                local_mass,
                crate::trial_messages::TankUpdateSource::Init3,
                &self.config.combat,
                crate::blueprints::garage_mode(empty_plan.id),
            )
            .map_err(|_| IdentityError::Protocol)?,
        );
        let mode_tick = self.mode_matches.get_mut(&room_id).map(|mode| {
            if mode.is_started() {
                mode.rejoin(guid, tower_position)
            } else {
                mode.start(now, tower_position)
            }
        });
        if let Some(tick) = mode_tick {
            let (own, other) = {
                let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
                Self::split_arena_frames(room, tick.frames, Some(game.ticket))
            };
            output.extend(own);
            for (ticket, frames) in other {
                self.deliver(ticket, frames)?;
            }
        }
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture)
        {
            let (created, frames) = {
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                let poses = Self::capture_barrier_poses(room)?;
                let created = room.ensure_prepare_barriers(&poses);
                (created, room.prepare_barrier_frames())
            };
            if !frames.is_empty() {
                output.extend(frames.iter().cloned());
                if created {
                    let recipients = self
                        .rooms
                        .get(room_id)
                        .map(|room| {
                            room.members
                                .iter()
                                .filter(|(ticket, member)| {
                                    **ticket != game.ticket && member.entered
                                })
                                .map(|(ticket, _)| *ticket)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    for ticket in recipients {
                        self.deliver(ticket, frames.clone())?;
                    }
                }
            }
        }
        let (targets, current) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            (
                crate::capture_spectator::observe_targets(room, guid),
                self.capture_spectators
                    .get(&game.ticket)
                    .map(|entry| entry.target),
            )
        };
        let selected = targets
            .iter()
            .find(|entry| Some(entry.0) == current)
            .or_else(|| targets.first());
        let observe_target = if let Some((target, name)) = selected {
            Some(self.set_room_spectator_target(&game.ticket, room_id, *target, name)?)
        } else {
            None
        };
        output.extend(self.team_init_frames(room_id, game.ticket)?);
        let local_team = self.mode_matches.get(&room_id).and_then(|mode| {
            mode.participant_team(guid).or_else(|| {
                current
                    .filter(|target| *target != 0)
                    .and_then(|target| mode.participant_team(target))
            })
        });
        output.extend(self.capture_revive_frames(room_id, local_team)?);
        output.push(crate::capture_spectator::encode_set_is_spectator(true));
        output.push(crate::capture_spectator::encode_observe_start(true, false));
        output.push(crate::arena_messages::toggle_simulate(0, false));
        if let Some(frame) = observe_target {
            output.push(frame);
        }
        output.push(crate::capture_spectator::encode_observe_list(
            &targets.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        ));
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended)
            && let Some(frame) = self.spectator_settle_frame(room_id)
        {
            self.spectator_settled.insert(room_id);
            output.push(frame);
        }
        Ok(output)
    }

    /// 4991 settle request, 4990 tank-plan switch, 3022 revive request and
    /// 3026 self destruct. The 700 family keeps its infinite-arena rules;
    /// 600/612 route death and revive through their mode state machines.
    fn game_arena_rules(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena_infinite::{ArenaRequest, ArenaTick, DMG_SRC_UNKNOWN, DamageSource};
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let guid = game.player.get() as u64;
        let now = unix_millis()? as f64 / 1000.0;
        // The client's own destruct report carries no killer guid, so it is an
        // unattributed death.
        if message_id == 3026 {
            if !payload.is_empty() {
                return Err(IdentityError::Protocol);
            }
            if self
                .rooms
                .get(room_id)
                .and_then(|room| room.members.get(&game.ticket))
                .is_some_and(|member| member.participation != crate::arena::Participation::Combat)
            {
                return Ok(Vec::new());
            }
            let tick = self.arena_death_tick(
                room_id,
                guid,
                DamageSource::environment(guid, DMG_SRC_UNKNOWN),
            )?;
            return self.apply_arena_tick(room_id, Some(game.ticket), tick);
        }
        let request = crate::arena_infinite::decode_request(message_id, payload)
            .ok_or(IdentityError::Protocol)?;
        if self.rooms.get(room_id).is_some_and(|room| room.match_type() == 1201) {
            // A duel only rebuilds on the next scene. Legacy revive and
            // settle requests cannot restore a body or finish a round here.
            return Ok(Vec::new());
        }
        if matches!(
            &request,
            ArenaRequest::Revive { .. } | ArenaRequest::SwitchTankPlan { .. }
        ) {
            self.restore_member_tank(game);
        }
        if self.mode_matches.contains_key(&room_id) {
            let tick = match request {
                ArenaRequest::Revive { .. } => self
                    .mode_matches
                    .get_mut(&room_id)
                    .expect("checked mode room")
                    .revive(guid, now),
                ArenaRequest::RequestReviveInfo | ArenaRequest::SwitchTankPlan { .. } => {
                    ArenaTick::default()
                }
                // These modes settle from their own win condition; a client
                // request cannot truncate the round.
                ArenaRequest::RequestSettle => return Err(IdentityError::WrongPhase),
            };
            return self.apply_arena_tick(room_id, Some(game.ticket), tick);
        }
        let tick = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let mut rules = room.infinite.take().ok_or(IdentityError::WrongPhase)?;
            let result = match request {
                ArenaRequest::RequestSettle => {
                    rules.settle_for(guid, now).map(|frames| ArenaTick {
                        frames,
                        ..Default::default()
                    })
                }
                ArenaRequest::Revive { .. } => rules.revive(guid, now),
                // 3046: the arena death path never opens the revive panel, so
                // this is acknowledged without inventing a 358 payload.
                ArenaRequest::RequestReviveInfo => Ok(ArenaTick::default()),
                // 4990 is accepted here; the actual tank swap needs the 4655
                // garage flow and is not guessed.
                ArenaRequest::SwitchTankPlan { .. } => Ok(ArenaTick::default()),
            };
            room.infinite = Some(rules);
            result.map_err(|_| IdentityError::Protocol)?
        };
        self.apply_arena_tick(room_id, Some(game.ticket), tick)
    }

    fn append_capture_watcher_death_frames(
        &self,
        room_id: crate::arena::RoomId,
        victim: u64,
        source: crate::arena_infinite::DamageSource,
        tick: &mut crate::arena_infinite::ArenaTick,
    ) {
        let Some(room) = self.rooms.get(room_id) else {
            return;
        };
        if !matches!(room.match_type(), 600 | 602 | 603 | 604) {
            return;
        }
        let Some(mode) = self.mode_matches.get(&room_id) else {
            return;
        };
        for ticket in self.capture_spectators.tickets_for_room(room_id) {
            let Some(member) = room.members.get(&ticket).filter(|member| member.entered) else {
                continue;
            };
            let guid = member.player.id.get() as u64;
            if mode.participant_alive(guid).is_none() {
                tick.frames.push(crate::arena_infinite::ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_infinite::encode_tank_die(victim, source),
                });
            }
        }
    }

    fn arena_death_tick(
        &mut self,
        room_id: crate::arena::RoomId,
        victim_guid: u64,
        source: crate::arena_infinite::DamageSource,
    ) -> Result<crate::arena_infinite::ArenaTick, IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        let mut tick = if self.rooms.get(room_id).is_some_and(|room| room.match_type() == 1201) {
            self.pk_1201_scene_death(room_id, victim_guid, source, now)?
        } else if self.mode_matches.contains_key(&room_id) {
            let tick = self
                .mode_matches
                .get_mut(&room_id)
                .expect("checked mode room")
                .record_death(victim_guid, source.player_id, source, now);
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let capture_death =
                !tick.frames.is_empty() && matches!(room.match_type(), 600 | 602 | 603 | 604);
            room.cancel_repair(victim_guid);
            room.aero_toggles.remove_owner(victim_guid);
            if let Some(ticket) = room
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == victim_guid)
                .map(|(ticket, _)| *ticket)
            {
                room.forces.retain(|_, force| force.owner != ticket);
                let member = room.members.get_mut(&ticket).unwrap();
                member.skills.clear();
                member.barrels.clear();
                member.shields.clear();
                member.beacon.clear();
                if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                    pending.remove(&ticket);
                }
                if capture_death {
                    member.participation = crate::arena::Participation::Choosing;
                    member.capture_selection_deadline = None;
                    member.capture_selection_preparing = false;
                }
            } else {
                room.bots.mark_dead(victim_guid);
            }
            tick
        } else {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let mut rules = room.infinite.take().ok_or(IdentityError::WrongPhase)?;
            let result = rules.apply_death_source(victim_guid, source, now);
            room.infinite = Some(rules);
            let tick = result.map_err(|_| IdentityError::Protocol)?;
            room.aero_toggles.remove_owner(victim_guid);
            if let Some(ticket) = room
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == victim_guid)
                .map(|(ticket, _)| *ticket)
            {
                room.forces.retain(|_, force| force.owner != ticket);
                let member = room.members.get_mut(&ticket).unwrap();
                member.skills.clear();
                member.barrels.clear();
                member.shields.clear();
                member.beacon.clear();
                if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                    pending.remove(&ticket);
                }
            } else {
                room.bots.mark_dead(victim_guid);
            }
            tick
        };
        if !tick.frames.is_empty() {
            tick.frames.extend(self.take_member_phantom_frames(room_id, victim_guid)
                .into_iter().map(|body| crate::arena_infinite::ArenaFrame { to: None, body }));
            self.append_capture_watcher_death_frames(room_id, victim_guid, source, &mut tick);
            if let Some(report) = self.death_report_body(room_id, victim_guid, source) {
                tick.frames.push(crate::arena_infinite::ArenaFrame {
                    to: None,
                    body: report?,
                });
            }
        }
        Ok(tick)
    }

    /// Pairs every broadcast Game301 with the Game302 status frame the native
    /// block reads (`block_inst.combat.hp_status`). The status is derived from
    /// the authoritative HP that Game301 already carries, so a blast, a bullet
    /// report and an action record all agree.
    fn with_hp_status_frames(
        room: Option<&crate::arena::ArenaRoom>,
        frames: Vec<crate::arena_infinite::ArenaFrame>,
    ) -> Vec<crate::arena_infinite::ArenaFrame> {
        let Some(room) = room else {
            return frames;
        };
        let mut out = Vec::with_capacity(frames.len() + 4);
        for frame in frames {
            let status = frame
                .to
                .is_none()
                .then(|| crate::arena_messages::combat_hp_body_parts(&frame.body))
                .flatten()
                .and_then(|(tank, block, hp)| {
                    let max_hp = room
                        .members
                        .values()
                        .find(|member| member.player.id.get() as u64 == tank)
                        .and_then(|member| member.health.get(&block))
                        .map(|health| health.max_hp)
                        .or_else(|| {
                            room.bots
                                .health(tank)
                                .and_then(|health| health.get(&block))
                                .map(|health| health.max_hp)
                        });
                    let status = max_hp
                        .map(|max_hp| crate::arena::combat::hp_status(hp, max_hp))
                        // A destroyed block is removed from both health maps
                        // before this pass. Zero HP still has the recovered
                        // DYING state even though its max HP is no longer
                        // addressable by block hash.
                        .or_else(|| (hp == 0).then_some(crate::arena::combat::HP_STATUS_DYING))?;
                    Some(crate::arena_messages::combat_hp_status(
                        tank,
                        block,
                        status,
                    ))
                });
            out.push(frame);
            if let Some(body) = status {
                out.push(crate::arena_infinite::ArenaFrame { to: None, body });
            }
        }
        out
    }

    /// Settles one hit without letting an arena-family core destruction force
    /// the 700 rules object. For 600/612 the mode state machine owns the death
    /// and respawn transition instead.
    fn room_hit_tick(
        &mut self,
        room_id: crate::arena::RoomId,
        mut outcome: crate::arena::HitOutcome,
        source: crate::arena_infinite::DamageSource,
        now: f64,
    ) -> Result<crate::arena_infinite::ArenaTick, IdentityError> {
        let applied_damage = f32::from(outcome.before_hp.saturating_sub(outcome.after_hp));
        if let Some(room) = self.rooms.get_mut(room_id)
            && room.match_type() == 1201
        {
            // Only a real room settlement reaches this path. This is a
            // private safety boundary, not the original round start.
            room.pk_1201_combat_started = true;
        }
        let direct_source_matches = source.source_type == crate::arena_infinite::DMG_SRC_SHOT
            && source.player_id != 0
            && source.player_id == outcome.damage_attacker;
        let pk_observation = self.capture_pk_1201_batch(
            room_id, &outcome, direct_source_matches, source,
        )?;
        // The blast queue can contain outcomes from several previously
        // resolved hits. Preserve each outcome's owner instead of attributing
        // the entire queue to the first hit passed to this method.
        let (mut copy_credit, fatal_attackers) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let mut credit = BTreeMap::<u64, (u32, u32)>::new();
            let mut fatal = BTreeMap::<u64, BTreeSet<u64>>::new();
            for (hit, trusted) in std::iter::once((&outcome, direct_source_matches))
                .chain(room.pending_blast_hits().map(|hit| (hit, true)))
            {
                let attacker = if trusted { hit.damage_attacker } else { 0 };
                if attacker != 0 && attacker != hit.target && hit.shield.is_none() {
                    let hp = u32::from(hit.before_hp.saturating_sub(hit.after_hp));
                    credit.entry(attacker).or_default().0 += hp;
                }
                if (hit.broken && crate::arena::combat::is_core(hit.block_type))
                    || hit.core_broken
                {
                    fatal.entry(hit.target).or_default().insert(attacker);
                }
            }
            (credit, fatal)
        };
        let firegun_hull_hit = applied_damage > 0.0
            && outcome.shield.is_none()
            && crate::arena::combat::firegun::is_firegun_weapon(source.weapon_type);
        let core_destroyed = outcome.broken && crate::arena::combat::is_core(outcome.block_type);
        let activity_core_destroyed = outcome.core_broken;
        let target = outcome.target;
        // The destroyed-skill-block Game360 body is delivered with this tick's
        // shared frames, after the room settled the break.
        let skill_plan_frame = outcome.skill_plan.take();
        let mode_active = self.mode_matches.contains_key(&room_id);
        let mut deaths = self
            .rooms
            .get(room_id)
            .ok_or(IdentityError::WrongPhase)?
            .pending_blast_core_targets();
        if core_destroyed {
            deaths.push(target);
        }
        // A 700 core kill settles inside room.hit_tick, but its skill HUD
        // cleanup and 1210 elimination report live on the identity side. Keep
        // that target in the same death list the fatal paths use.
        if activity_core_destroyed && !deaths.contains(&target) {
            deaths.push(target);
        }
        let mut stage_defeated = Vec::new();
        let mut tick = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if firegun_hull_hit && !deaths.contains(&target) {
                room.block_repair_until(
                    target,
                    now + crate::arena::combat::firegun::REPAIR_LOCK_SECONDS,
                );
            }
            let mut tick = room
                .hit_tick(outcome, source, now)
                .map_err(|_| IdentityError::Protocol)?;
            // Trial rooms have no capture/infinite death state machine.
            // Only their own recovered targets change life on a real core break.
            if room.match_type() == 800 {
                for &victim in &deaths {
                    let npc = room.bots.entry(victim).map(|entry| entry.npc_id);
                    if npc == Some(61000)
                        || (room.map_scene_id() == 111
                            && matches!(npc, Some(61010 | 61020 | 61021)))
                        || (room.map_scene_id() == 112 && matches!(npc, Some(61040 | 61050)))
                        || (room.map_scene_id() == 120 && npc == Some(61150))
                    {
                        if matches!(room.map_scene_id(), 112 | 120) && npc != Some(61000)
                            && let Some(attacker) = room.members.values().find_map(|member| {
                                let attacker = member.player.id.get() as u64;
                                (member.entered && fatal_attackers.get(&victim)
                                    .is_some_and(|owners| owners.contains(&attacker)))
                                    .then_some(attacker)
                            })
                        {
                            if room.map_scene_id() == 112 {
                                if !room.wave_credits.contains(&(victim, attacker)) {
                                    room.wave_credits.push((victim, attacker));
                                }
                            } else {
                                room.stage_1110_kill = Some((victim, attacker));
                            }
                        }
                        room.bots.mark_dead(victim);
                    }
                }
            }
            if let Some(body) = skill_plan_frame {
                tick.frames.push(crate::arena_infinite::ArenaFrame { to: None, body });
            }
            let hit_target = target;
            if room.cancel_repair(hit_target) {
                tick.frames.push(crate::arena_infinite::ArenaFrame {
                    to: Some(hit_target),
                    body: crate::arena_messages::encode_cancel_repair(hit_target),
                });
            }
            for (ticket, member) in &mut room.members {
                if deaths.contains(&(member.player.id.get() as u64)) {
                    member.beacon.clear();
                    room.aero_toggles.remove_owner(member.player.id.get() as u64);
                    if room.match_type == 800 {
                        member.dismantled = true;
                        member.participation = crate::arena::Participation::Choosing;
                        member.skills.clear();
                        member.barrels.clear();
                        stage_defeated.push((*ticket, member.player.id.get() as u64));
                    }
                    if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                        pending.remove(ticket);
                    }
                }
            }
            if mode_active {
                for &target in &deaths {
                    if let Some(ticket) = room
                        .members
                        .iter()
                        .find(|(_, member)| member.player.id.get() as u64 == target)
                        .map(|(ticket, _)| *ticket)
                    {
                        room.forces.retain(|_, force| force.owner != ticket);
                        let member = room.members.get_mut(&ticket).unwrap();
                        member.skills.clear();
                        member.barrels.clear();
                        member.shields.clear();
                    } else {
                        room.bots.mark_dead(target);
                    }
                }
            }
            tick
        };
        self.apply_pk_1201_batch(room_id, pk_observation, now, &mut tick)?;
        for (ticket, guid) in stage_defeated {
            if let Some(trial) = self.game_sessions.get_mut(&ticket)
                .and_then(Option::as_mut)
                .and_then(|session| session.trial.as_mut())
            {
                let melee_stage = trial.stage() == crate::trial::MELEE_STAGE_ID;
                let wave_stage = trial.stage() == crate::trial::WAVE_STAGE_ID;
                let frames = if wave_stage {
                    trial.defeat_wave()
                } else if melee_stage {
                    trial.defeat_melee_stage()
                } else if matches!(trial.stage(), crate::trial::SHIELD_STAGE_ID | crate::trial::JET_STAGE_ID) {
                    trial.defeat_ring_course()
                } else if trial.stage() == crate::trial::EMP_STAGE_ID {
                    trial.defeat_emp_stage()
                } else {
                    trial.defeat_first_stage()
                };
                if (melee_stage || wave_stage || trial.stage() == crate::trial::EMP_STAGE_ID) && !frames.is_empty()
                    && let Some(room) = self.rooms.get_mut(room_id)
                {
                    room.wave_credits.clear();
                    room.stage_1110_kill = None;
                    tick.frames.extend(room.bots.clear().into_iter().map(|body| {
                        crate::arena_infinite::ArenaFrame { to: Some(guid), body }
                    }));
                }
                tick.frames.extend(frames.into_iter().map(|body| {
                    crate::arena_infinite::ArenaFrame { to: Some(guid), body }
                }));
            }
        }
        // Game301 only carries absolute HP. The native block keeps its HUD
        // state in `block_inst.combat.hp_status`, which only Game302
        // `c_combat_sync_hp_status` writes, so every settled hit above gets the
        // status the recovered `block_combat.hp` setter would derive.
        tick.frames = Self::with_hp_status_frames(self.rooms.get(room_id), tick.frames);
        if !deaths.is_empty() {
            let mut cleanup = Vec::new();
            for target in &deaths {
                cleanup.extend(self.take_skill_frames(room_id, Some(*target), true));
                cleanup.extend(self.take_member_phantom_frames(room_id, *target));
            }
            tick.frames.extend(
                cleanup
                    .into_iter()
                    .map(|body| crate::arena_infinite::ArenaFrame { to: None, body }),
            );
        }
        if mode_active {
            for target in &deaths {
                let (mut death, confirmed_kill) = self
                    .mode_matches
                    .get_mut(&room_id)
                    .expect("checked mode room")
                    .record_death_with_kill_confirmation(*target, source.player_id, source, now);
                if confirmed_kill
                    && source.source_type == crate::arena_infinite::DMG_SRC_SHOT
                    && source.player_id != 0
                    && fatal_attackers.get(target).is_some_and(|owners| {
                        owners.len() == 1 && owners.contains(&source.player_id)
                    })
                {
                    copy_credit.entry(source.player_id).or_default().1 += 1;
                }
                if !death.frames.is_empty() {
                    let room = self
                        .rooms
                        .get_mut(room_id)
                        .ok_or(IdentityError::WrongPhase)?;
                    if matches!(room.match_type(), 600 | 602 | 603 | 604) {
                        room.cancel_repair(*target);
                        if let Some(member) = room
                            .members
                            .values_mut()
                            .find(|member| member.player.id.get() as u64 == *target)
                        {
                            // Weapon hits use this path, not arena_death_tick.
                            // Keep the participant gate identical for both so
                            // dead tanks cannot continue to fire or use skills.
                            member.participation = crate::arena::Participation::Choosing;
                            member.capture_selection_deadline = None;
                            member.capture_selection_preparing = false;
                        }
                    }
                    self.append_capture_watcher_death_frames(room_id, *target, source, &mut death);
                }
                tick.frames.extend(death.frames);
                tick.revivals.extend(death.revivals);
                tick.ended |= death.ended;
            }
        }
        if !copy_credit.is_empty() {
            let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
            let mut copies = std::mem::take(&mut room.copy_tanks);
            let now = Instant::now();
            for (&attacker, &(damage, kills)) in &copy_credit {
                tick.frames.extend(copies.credit_settlement(
                    room,
                    &self.config.combat,
                    attacker,
                    damage,
                    kills,
                    now,
                ));
            }
            room.copy_tanks = copies;
            let mut cluster_energy = std::mem::take(&mut room.cluster_showroom_energy);
            for (attacker, (damage, _)) in copy_credit {
                tick.frames.extend(cluster_energy.credit_settlement(
                    room,
                    &self.config.combat,
                    attacker,
                    damage,
                    now,
                ));
            }
            room.cluster_showroom_energy = cluster_energy;
        }
        for target in deaths.iter().copied().collect::<BTreeSet<_>>() {
            if let Some(report) = self.death_report_body(room_id, target, source) {
                tick.frames.push(crate::arena_infinite::ArenaFrame {
                    to: None,
                    body: report?,
                });
            }
        }
        // Credit real eliminations with the room's actual mode, including 700.
        let killer = source.player_id;
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let mode = room.match_type;
        let human_killer = room
            .members
            .values()
            .any(|member| member.player.id.get() as u64 == killer);
        if human_killer {
            let mut activity_deaths = deaths.iter().copied().collect::<BTreeSet<_>>();
            if activity_core_destroyed {
                activity_deaths.insert(target);
            }
            let kills = activity_deaths
                .iter()
                .filter(|target| **target != killer && **target > 0)
                .count() as u32;
            for target in activity_deaths {
                if target != killer && target > 0 {
                    let player = crate::players::PlayerId::from_i64(killer as i64);
                    let frames = self.client_activity_event(player, "kill", 1, Some(mode))?;
                    tick.frames.extend(frames.into_iter().map(|body| {
                        crate::arena_infinite::ArenaFrame {
                            to: Some(killer),
                            body,
                        }
                    }));
                }
            }
            // `info_ult_skill.energy_inc_per_dmg` / `_per_kill` are credited
            // here because this is the single settlement point that sees both
            // the dealt HP and the eliminations of one hit.
            let credit =
                self.credit_ultimate_shield_energy(room_id, killer, applied_damage, kills)?;
            tick.frames.extend(credit);
        }
        Ok(tick)
    }

    /// Credit an attacker's `skill_shield_ult` ledger with
    /// `energy_inc_per_dmg * damage + energy_inc_per_kill * kills`.
    fn credit_ultimate_shield_energy(
        &mut self,
        room_id: crate::arena::RoomId,
        attacker: u64,
        damage: f32,
        kills: u32,
    ) -> Result<Vec<crate::arena_infinite::ArenaFrame>, IdentityError> {
        if attacker == 0 || (damage <= 0.0 && kills == 0) {
            return Ok(Vec::new());
        }
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let Some(ticket) = room
            .members
            .iter()
            .find(|(_, member)| member.player.id.get() as u64 == attacker)
            .map(|(ticket, _)| *ticket)
        else {
            return Ok(Vec::new());
        };
        let Some(member) = room.members.get_mut(&ticket) else {
            return Ok(Vec::new());
        };
        let block_guids: Vec<u64> = member.skills.keys().copied().collect();
        let mut frames = Vec::new();
        for block_guid in block_guids {
            let Some(block_hash) = member
                .health
                .iter()
                .find(|(_, block)| block.block_guid == block_guid)
                .map(|(block_hash, _)| *block_hash)
            else {
                continue;
            };
            let Some(state) = member.skills.get_mut(&block_guid) else {
                continue;
            };
            let Some(sync) = state.grant_ultimate_shield(damage, kills) else {
                continue;
            };
            let Some(status) = sync.status else {
                continue;
            };
            frames.push(crate::arena_infinite::ArenaFrame {
                to: None,
                body: crate::arena_messages::combat_sync_shield(
                    attacker,
                    block_hash,
                    sync.enabled,
                    status,
                ),
            });
        }
        Ok(frames)
    }

    /// Room driver: auto revive, periodic 1601 and the settle at timeout.
    /// Advances the native teleport aircraft timeline: 341 rope, 343 fly, then
    /// 342 finish, each followed by the matching 344 sync.
    fn flush_teleport_flights(&mut self) -> Result<(), IdentityError> {
        if self.teleport_flights.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let rooms: Vec<_> = self.teleport_flights.keys().copied().collect();
        for room_id in rooms {
            let Some(mut flights) = self.teleport_flights.remove(&room_id) else {
                continue;
            };
            let mut keep = Vec::new();
            let mut deliveries: Vec<([u8; 32], Vec<Vec<u8>>)> = Vec::new();
            for mut flight in flights.drain(..) {
                if flight.due > now {
                    keep.push(flight);
                    continue;
                }
                let Some(room) = self.rooms.get(room_id) else {
                    continue;
                };
                let Some(member) = room.members.get(&flight.requester) else {
                    continue;
                };
                let aircraft_frame = crate::arena_skills::teleport_aircraft_frame(
                    flight.next_message,
                    flight.aircraft,
                );
                let sync_frame = crate::arena_skills::teleport_sync_frame(
                    flight.player,
                    member.snapshot.pos,
                    member.snapshot.rotation,
                    flight.aircraft,
                    flight.next_phase,
                    flight.dst,
                );
                for (ticket, _) in room.members.iter().filter(|(_, other)| other.entered) {
                    deliveries.push((*ticket, vec![aircraft_frame.clone(), sync_frame.clone()]));
                }
                match flight.next_message {
                    341 => {
                        flight.next_message = 343;
                        flight.next_phase = crate::arena_skills::TELEPORT_PHASE_PULLUP;
                        flight.due =
                            now + Duration::from_secs_f32(crate::arena_skills::TELEPORT_ROPE_TIME);
                        keep.push(flight);
                    }
                    343 => {
                        flight.next_message = 342;
                        flight.next_phase = crate::arena_skills::TELEPORT_PHASE_LEAVE;
                        flight.due =
                            now + Duration::from_secs_f32(crate::arena_skills::TELEPORT_LEAVE_TIME);
                        keep.push(flight);
                    }
                    _ => {
                        // 342 c_teleport_finish landed the tank on the plane.
                        if let Some(member) = self
                            .rooms
                            .get_mut(room_id)
                            .and_then(|room| room.members.get_mut(&flight.requester))
                        {
                            member.snapshot.pos = flight.dst;
                            member.beacon.clear();
                            if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                                pending.remove(&flight.requester);
                            }
                        }
                    }
                }
            }
            if !keep.is_empty() {
                self.teleport_flights.insert(room_id, keep);
            }
            for (ticket, frames) in deliveries {
                if self.game_sessions.contains_key(&ticket) {
                    self.deliver(ticket, frames)?;
                }
            }
        }
        Ok(())
    }

    /// Run server-owned detectors and clear the 1001
    /// revive buff after its five-second window.
    fn tick_arena_instruments(&mut self, now: f64) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let fallback = std::sync::Arc::clone(&self.arena_geometry);
            let deliveries = {
                let Some(room) = self.rooms.get_mut(room_id) else {
                    continue;
                };
                let geometry = room.geometry.clone().unwrap_or(fallback);
                let mut frames = crate::identity_instruments::tick_detectors(room, now, |from, to| {
                    geometry.line_of_sight(from, to) == Some(true)
                });
                let mut due = Vec::new();
                room.revive_buffs.retain(|buff| {
                    if now >= buff.del_at {
                        due.push(buff.guid);
                        false
                    } else {
                        true
                    }
                });
                for guid in due {
                    frames.push(crate::arena_infinite::ArenaFrame {
                        to: None,
                        body: crate::combat_status::encode_buff_del(guid, 1001, 0),
                    });
                }
                Self::split_arena_frames(room, frames, None).1
            };
            for (ticket, frames) in deliveries {
                if self.game_sessions.contains_key(&ticket) {
                    self.deliver(ticket, frames)?;
                }
            }
        }
        Ok(())
    }

    pub fn tick_arena_rooms(&mut self) -> Result<(), IdentityError> {
        let tick_time = Instant::now();
        self.expire_disconnected_room_sessions_at(tick_time)?;
        self.flush_pending_physics(tick_time)?;
        self.tick_room_tethers(tick_time)?;
        self.tick_room_charge_rays(tick_time)?;
        self.tick_room_bomb_planes(tick_time)?;
        self.tick_room_quantum(tick_time)?;
        self.tick_room_shock(tick_time)?;
        self.tick_room_mines(tick_time)?;
        self.tick_room_emp_traps(tick_time)?;
        self.tick_room_guide_3604010(tick_time)?;
        self.tick_room_cluster_tracker(tick_time)?;
        self.tick_room_airdefence(tick_time)?;
        self.tick_room_detector_flights(tick_time)?;
        self.tick_room_phantom_decoys(tick_time)?;
        self.tick_room_vehicle_copies(tick_time)?;
        if !self.bombardments.is_empty() {
            let mut bombardments = std::mem::take(&mut self.bombardments);
            let advanced = self.tick_room_bombardments(&mut bombardments, tick_time);
            self.bombardments = bombardments;
            advanced?;
        }
        self.tick_room_flash(tick_time)?;
        let mut remote_bombs = std::mem::take(&mut self.remote_bombs);
        let remote_tick = self.tick_remote_bombs(&mut remote_bombs, tick_time);
        self.remote_bombs = remote_bombs;
        remote_tick?;
        self.tick_room_gravity_guns(tick_time)?;
        self.tick_room_magnets(tick_time)?;
        self.tick_private_votes(tick_time)?;
        self.flush_private_kicks()?;
        // Room ticks also credit play time for sessions that stay in a match;
        // the same 30 s throttle keeps this off the per-frame path.
        let play_tickets: Vec<_> = self
            .game_sessions
            .iter()
            .filter(|(_, session)| {
                session
                    .as_ref()
                    .is_some_and(|session| session.disconnected_at.is_none())
            })
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in play_tickets {
            let credit = self
                .game_sessions
                .get_mut(&ticket)
                .and_then(Option::as_mut)
                .and_then(|game| Self::take_play_credit(game, PLAY_TIME_FLUSH_SECONDS));
            self.credit_play_time(credit)?;
        }
        let now = unix_millis()? as f64 / 1000.0;
        self.apply_live_admin(unix_millis().unwrap_or(0));
        self.flush_teleport_flights()?;
        let mode_rooms: Vec<_> = self.mode_matches.keys().copied().collect();
        for room_id in mode_rooms {
            let Some(room) = self.rooms.get(room_id) else {
                self.mode_matches.remove(&room_id);
                continue;
            };
            let capture_room = matches!(room.match_type(), 600 | 602 | 603 | 604);
            let participants: Vec<_> = room
                .members
                .values()
                .filter(|member| {
                    member.entered && member.participation == crate::arena::Participation::Combat
                })
                .map(|member| modes::ParticipantView {
                    guid: member.player.id.get() as u64,
                    position: member.snapshot.pos,
                    entered: true,
                    alive: true,
                })
                .chain(room.bots.guids().into_iter().filter_map(|guid| {
                    room.bots.actor(guid).map(|actor| modes::ParticipantView {
                        guid,
                        position: actor.snapshot().pos,
                        entered: true,
                        alive: actor.is_alive(),
                    })
                }))
                .collect();
            let mut tick = self
                .mode_matches
                .get_mut(&room_id)
                .expect("listed mode room")
                .tick(now, &participants);
            self.sync_football_combat_roster(room_id);
            if tick.ended {
                self.clear_room_balloons(room_id)?;
                let cleanup = self.take_skill_frames(room_id, None, false);
                tick.frames.extend(
                    cleanup
                        .into_iter()
                        .map(|body| crate::arena_infinite::ArenaFrame { to: None, body }),
                );
            }
            if !tick.frames.is_empty() || !tick.revivals.is_empty() || tick.ended {
                self.apply_arena_tick(room_id, None, tick)?;
            } else if capture_room {
                self.complete_capture_tank_selections(room_id, None)?;
            }
            if self
                .mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_ended)
                && !self.spectator_settled.contains(&room_id)
                && let Some(frame) = self.spectator_settle_frame(room_id)
            {
                self.spectator_settled.insert(room_id);
                for ticket in self.capture_spectators.tickets_for_room(room_id) {
                    self.deliver(ticket, vec![frame.clone()])?;
                }
            }
            // The 10 s preparation window just closed (or the match ended):
            // destroy both native shield doors with the generic Game21 body.
            if !self
                .mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_preparing_capture)
            {
                let release = self
                    .rooms
                    .get_mut(room_id)
                    .map(crate::arena::ArenaRoom::release_prepare_barriers)
                    .unwrap_or_default();
                if !release.is_empty() {
                    let recipients: Vec<_> = self
                        .rooms
                        .get(room_id)
                        .map(|room| {
                            room.members
                                .iter()
                                .filter(|(_, member)| member.entered)
                                .map(|(ticket, _)| *ticket)
                                .collect()
                        })
                        .unwrap_or_default();
                    for ticket in recipients {
                        self.deliver(ticket, release.clone())?;
                    }
                }
            }
        }
        for (room_id, tick) in self.rooms.tick_infinite(now) {
            self.apply_arena_tick(room_id, None, tick)?;
        }
        // Repair-kit cooling transitions and authoritative finish frames for
        // both humans and robots. A bot pickup only starts the native channel;
        // HP is restored here when prepare+cast completes.
        let room_ids = self.rooms.ids();
        for room_id in room_ids {
            let (kit_frames, due) = {
                let Some(room) = self.rooms.get_mut(room_id) else {
                    continue;
                };
                (room.sync_repair_kits(now), room.due_repairs(now))
            };
            if !kit_frames.is_empty() {
                let recipients = self
                    .rooms
                    .get(room_id)
                    .map(|room| {
                        room.members
                            .iter()
                            .filter(|(_, member)| member.entered)
                            .map(|(ticket, _)| *ticket)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for ticket in recipients {
                    self.deliver(ticket, kit_frames.clone())?;
                }
            }
            for guid in due {
                let frames = self.heal_participant_full(room_id, guid)?;
                if frames.is_empty() {
                    continue;
                }
                let recipients = self
                    .rooms
                    .get(room_id)
                    .map(|room| {
                        room.members
                            .iter()
                            .filter(|(_, member)| member.entered)
                            .map(|(ticket, _)| *ticket)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut all = frames;
                all.push(crate::arena_messages::encode_finish_repair(guid));
                for ticket in recipients {
                    self.deliver(ticket, all.clone())?;
                }
            }
        }
        // Native tool modules: keep the per-member space-beacon history fresh
        // and advance server-owned detector entities (382/383).
        self.tick_arena_instruments(now)?;
        self.tick_infinite_bot_wait(tick_time)?;
        self.tick_room_balloon_bombs(tick_time)?;
        self.tick_bot_rooms()?;
        self.tick_stage_1110()?;
        self.tick_projection_combat(tick_time)?;
        self.tick_observers()?;
        self.tick_skill_ammunition()?;
        self.tick_room_gatlings(Instant::now())?;
        self.tick_stage_gatling(Instant::now())?;
        self.tick_room_fireguns(Instant::now())?;
        self.tick_ultimate_shields()?;
        self.tick_ordinary_shields(tick_time)?;
        self.tick_combat_buffs(now)?;
        self.flush_entry_combat_state()?;
        self.tick_ult_ready_state()?;
        self.tick_weapon_cd_state(Instant::now())?;
        self.tick_pk_1201_rounds_at(tick_time)?;
        self.publish_live_snapshot();
        Ok(())
    }

    /// Relay at most one Game1028 pose per sender on each room tick.
    fn flush_pending_physics(&mut self, now: Instant) -> Result<(), IdentityError> {
        let pending = std::mem::take(&mut self.pending_physics);
        let mut deliveries = Vec::new();
        let mut movements = Vec::new();
        for (room_id, snapshots) in pending {
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let melee_stage = room.match_type() == 800 && room.map_scene_id() == 111;
            let recipients: Vec<_> = room
                .members
                .iter()
                .filter(|(_, member)| member.entered)
                .map(|(ticket, _)| *ticket)
                .collect();
            for (sender, movement) in snapshots {
                let snapshot = movement.after;
                let Some(member) = room.members.get_mut(&sender) else {
                    continue;
                };
                if !member.entered || member.dismantled {
                    continue;
                }
                let sync_interval = member
                    .last_relayed_physics_frame
                    .and_then(|previous| snapshot.frame_cnt.checked_sub(previous))
                    .and_then(|stride| u8::try_from(stride).ok())
                    .filter(|stride| *stride > 0)
                    .unwrap_or(1);
                member.last_relayed_physics_frame = Some(snapshot.frame_cnt);
                let body = crate::arena_messages::physics_interval(
                    member.player.id.get() as u64,
                    &snapshot,
                    sync_interval,
                );
                for ticket in &recipients {
                    if *ticket != sender {
                        deliveries.push((*ticket, body.clone()));
                    }
                }
                if !melee_stage && movement.moving() {
                    movements.push((room_id, sender, movement));
                }
            }
        }
        for (ticket, body) in deliveries {
            if self.game_sessions.get(&ticket).is_some_and(Option::is_some) {
                self.deliver(ticket, vec![body])?;
            }
        }
        for (room_id, sender, movement) in movements {
            self.settle_passive_melee(room_id, sender, movement, now)?;
        }
        self.tick_active_melee_trials(now)
    }

    fn apply_live_admin(&mut self, now_ms: u64) {
        self.live.refresh_penalties();
        let commands = self.live.read_commands();
        for command in commands {
            if !self.live.mark_command(&command.id) {
                continue;
            }
            let result = self.execute_live_command(&command, now_ms);
            self.live.record_result(result);
        }
        for group in self.live.read_group_outbox() {
            let id = format!("group:{}", group.id);
            if !self.live.mark_command(&id) {
                continue;
            }
            let kind = if group.channel == "group_directory" {
                "group_directory"
            } else {
                "group_message"
            };
            let result = match self.deliver_group_outbox(&group, now_ms) {
                Ok(reason) => CommandResult::ok(&id, kind, reason),
                Err(error) => CommandResult::error(&id, kind, error),
            };
            self.live.record_result(result);
        }
    }

    /// Requirement 22 delivery: the backend only writes SQLite rows and the
    /// outbox trigger; every live frame is built here so the backend-created
    /// group and its messages use the same `614/615/1502` encoding as in-game
    /// sends. `group_directory` triggers push the directory only.
    fn deliver_group_outbox(
        &mut self,
        group: &crate::live_snapshot::GroupMessage,
        now_ms: u64,
    ) -> Result<String, &'static str> {
        let Some(social) = self.social.as_mut() else {
            return Err("social hub unavailable");
        };
        let outbound = if group.channel == "group_directory" {
            if group.to.is_empty() {
                return Err("group directory has no recipients");
            }
            social
                .group_directory_outbounds(&group.to)
                .map_err(|_| "group directory query failed")?
        } else {
            let Some(raw_group) = group.group.as_deref() else {
                return Err("group message has no group id");
            };
            let group_id = raw_group
                .trim()
                .parse::<i64>()
                .map_err(|_| "group message id is not numeric")?;
            social
                .group_outbox_frames(group_id, now_ms)
                .map_err(|error| match error {
                    crate::social::SocialError::UnknownGroup => "group not found",
                    _ => "group delivery failed",
                })?
        };
        let count = outbound.len();
        if count == 0 {
            return Err("group delivery has no online recipients");
        }
        let frames = self
            .relay_outbound(u64::MAX, outbound)
            .map_err(|_| "group delivery relay failed")?;
        let _ = frames;
        Ok(format!("group frames queued: {count}"))
    }

    fn execute_live_command(&mut self, command: &AdminCommand, now_ms: u64) -> CommandResult {
        match command.kind.as_str() {
            "clan_refresh" => match self.live_clan_refresh(command) {
                Ok(reason) => CommandResult::ok(&command.id, &command.kind, reason),
                Err(error) => CommandResult::error(&command.id, &command.kind, error),
            },
            "kick" => match self.live_kick(command) {
                Ok(reason) => CommandResult::ok(&command.id, &command.kind, reason),
                Err(error) => CommandResult::error(&command.id, &command.kind, error),
            },
            "delete_room" => match self.live_delete_room(command) {
                Ok(reason) => CommandResult::ok(&command.id, &command.kind, reason),
                Err(error) => CommandResult::error(&command.id, &command.kind, error),
            },
            "force_spectate" => match self.live_force_spectate(command) {
                Ok(reason) => CommandResult::ok(&command.id, &command.kind, reason),
                Err(error) => CommandResult::error(&command.id, &command.kind, error),
            },
            "season_set" => match self.live_set_season(command) {
                Ok(reason) => CommandResult::ok(&command.id, &command.kind, reason),
                Err(error) => CommandResult::error(&command.id, &command.kind, error),
            },
            "mute" => {
                let Some(guid) = command_guid(&command.payload) else {
                    return CommandResult::error(&command.id, &command.kind, "missing player id");
                };
                let until = command
                    .payload
                    .get("until_ms")
                    .or_else(|| command.payload.get("expires_at"))
                    .and_then(extra_u64)
                    .unwrap_or_else(|| {
                        command
                            .payload
                            .get("duration_seconds")
                            .and_then(extra_u64)
                            .map(|seconds| now_ms.saturating_add(seconds.saturating_mul(1000)))
                            .unwrap_or(0)
                    });
                let scopes: Vec<String> = command
                    .payload
                    .get("scopes")
                    .and_then(serde_json::Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .or_else(|| {
                        command
                            .payload
                            .get("scope")
                            .and_then(serde_json::Value::as_str)
                            .map(|scope| vec![scope.to_owned()])
                    })
                    .unwrap_or_default();
                self.live.mutes().set(guid, until, scopes);
                CommandResult::ok(&command.id, &command.kind, "mute applied")
            }
            _ => CommandResult::error(
                &command.id,
                &command.kind,
                format!("unsupported command type {}", command.kind),
            ),
        }
    }

    /// Admin season switch. The panel already wrote `world.json`, so this only
    /// mirrors the value into the running `World`, which changes the season in
    /// every later `Game45`, and pushes the real `702/705` pair to clients that
    /// are already in a scene.
    fn live_set_season(&mut self, command: &AdminCommand) -> Result<String, String> {
        let raw = command
            .payload
            .get("season_id")
            .and_then(extra_u64)
            .ok_or("missing season id")?;
        if raw > 25 {
            return Err("season id outside the recovered 0..=25 range".to_owned());
        }
        let season_id = raw as u32;
        let changed = self.world.set_season(season_id);
        if season_id == 0 {
            return Ok(format!(
                "season disabled {}",
                if changed { "applied" } else { "unchanged" }
            ));
        }
        let frames = self.season_sync_frames();
        let tickets: Vec<[u8; 32]> = self
            .game_sessions
            .iter()
            .filter(|(_, session)| {
                session
                    .as_ref()
                    .is_some_and(|session| session.phase == Phase::GameConnected)
            })
            .map(|(ticket, _)| *ticket)
            .collect();
        let mut delivered = 0_usize;
        for ticket in tickets {
            if self.deliver(ticket, frames.clone()).is_ok() {
                delivered += 1;
            }
        }
        Ok(format!(
            "season {season_id} {}; 702/705 queued for {delivered} scene session(s)",
            if changed { "applied" } else { "unchanged" }
        ))
    }

    fn live_kick(&mut self, command: &AdminCommand) -> Result<&'static str, String> {
        let guid = command_guid(&command.payload).ok_or("missing player id")?;
        let requested_room = command.payload.get("room_id").and_then(extra_u64);
        let kind = live_command_room_kind(&command.payload)?;
        let mut candidates = BTreeSet::new();
        if kind.as_deref().is_none_or(|kind| kind == "match") {
            if let Some(room_id) = requested_room {
                if self.arena_contains_guid(room_id, guid) {
                    candidates.insert(("match", room_id));
                }
            } else if let Some(room_id) = self.find_room_for_guid(guid) {
                candidates.insert(("match", room_id));
            }
        }
        if kind.as_deref().is_none_or(|kind| kind == "lobby") {
            for room_id in self.lobby_rooms_for_guid(guid)? {
                if requested_room.is_none_or(|requested| requested == room_id) {
                    candidates.insert(("lobby", room_id));
                }
            }
        }
        match candidates.len() {
            0 => Err("player is not in the selected room".to_owned()),
            1 => {
                let (kind, room_id) = candidates
                    .into_iter()
                    .next()
                    .expect("one candidate was checked above");
                match kind {
                    "match" => self.kick_member(room_id, guid),
                    "lobby" => self.kick_lobby_member(room_id, guid),
                    _ => Err("invalid room namespace".to_owned()),
                }
            }
            _ => Err("room selector is ambiguous; provide kind".to_owned()),
        }
    }

    fn live_delete_room(&mut self, command: &AdminCommand) -> Result<&'static str, String> {
        let requested_room = command
            .payload
            .get("room_id")
            .and_then(extra_u64)
            .ok_or("missing room id")?;
        let kind = live_command_room_kind(&command.payload)?;
        let mut candidates = BTreeSet::new();
        if kind.as_deref().is_none_or(|kind| kind == "match")
            && self.rooms.get(requested_room).is_some()
        {
            candidates.insert("match");
        }
        if kind.as_deref().is_none_or(|kind| kind == "lobby")
            && self.lobby_room_exists(requested_room)?
        {
            candidates.insert("lobby");
        }
        let kind = match candidates.len() {
            0 => return Err("room not found".to_owned()),
            1 => *candidates.first().expect("one candidate was checked above"),
            _ => return Err("room selector is ambiguous; provide kind".to_owned()),
        };
        if kind == "lobby" {
            return self.delete_lobby_room(requested_room);
        }
        let room_id = requested_room;
        let room = self.rooms.get(room_id).ok_or("room not found")?;
        if room.match_type() == 0
            && room.lobby_room_id() == Some(crate::lobby_rooms::LOBBY_ROOM_ID)
        {
            return Err("fixed system room cannot be deleted".to_owned());
        }
        let members: Vec<(crate::arena::MemberId, u64)> = room
            .members
            .iter()
            .map(|(ticket, member)| (*ticket, member.player.id.get() as u64))
            .collect();
        if members.is_empty() {
            return Err("room is empty".to_owned());
        }
        for (_, guid) in &members {
            let _ = self.leave_arena_services(*guid, room_id);
        }
        let deletes: Vec<_> = members
            .iter()
            .map(|(_, guid)| crate::arena_messages::delete_entity(*guid))
            .collect();
        for (ticket, _) in &members {
            let _ = self.deliver(*ticket, deletes.clone());
        }
        for (ticket, guid) in &members {
            self.rooms.leave(room_id, *ticket);
            self.capture_spectators.remove(ticket);
            if let Some(mode) = self.mode_matches.get_mut(&room_id) {
                mode.remove(*guid);
            }
            if let Some(Some(game)) = self.game_sessions.get_mut(ticket) {
                game.arena = None;
                game.leaving_arena = false;
                game.retired_combat = None;
                game.pk_1201_handoff = None;
            }
        }
        self.mode_matches.remove(&room_id);
        self.combat_buffs.remove(&room_id);
        self.shield_hit_last.retain(|key, _| key.0 != room_id);
        self.auto_gun_last_hit.retain(|key, _| key.0 != room_id);
        self.auto_gun_notes.retain(|key| key.0 != room_id);
        self.skill_placements.remove(&room_id);
        self.teleport_flights.remove(&room_id);
        self.aoi_missiles.remove(&room_id);
        self.spectator_settled.remove(&room_id);
        self.activity_settled.remove(&room_id);
        Ok("room_deleted")
    }

    fn arena_contains_guid(&self, room_id: u64, guid: u64) -> bool {
        self.rooms.get(room_id).is_some_and(|room| {
            room.members
                .values()
                .any(|member| member.player.id.get() as u64 == guid)
        })
    }

    fn lobby_rooms_for_guid(&self, guid: u64) -> Result<Vec<u64>, String> {
        let Some(lobby) = self.lobby.as_ref() else {
            return Ok(Vec::new());
        };
        let player = PlayerId::from_i64(guid as i64);
        let mut rooms = Vec::new();
        if let Some(room_id) = lobby
            .member_room(player)
            .map_err(|_| "lobby store read failed")?
        {
            rooms.push(room_id);
        }
        if let Some(room_id) = lobby
            .watcher_room(player)
            .map_err(|_| "lobby store read failed")?
            && !rooms.contains(&room_id)
        {
            rooms.push(room_id);
        }
        Ok(rooms)
    }

    fn lobby_room_exists(&self, room_id: u64) -> Result<bool, String> {
        let Some(lobby) = self.lobby.as_ref() else {
            return Ok(false);
        };
        lobby
            .snapshot(room_id)
            .map(|snapshot| snapshot.is_some())
            .map_err(|_| "lobby store read failed".to_owned())
    }

    fn kick_lobby_member(&mut self, room_id: u64, guid: u64) -> Result<&'static str, String> {
        let Some(lobby) = self.lobby.as_ref() else {
            return Err("lobby store unavailable".to_owned());
        };
        let player = PlayerId::from_i64(guid as i64);
        let member = lobby
            .member_room(player)
            .map_err(|_| "lobby store read failed")?
            == Some(room_id);
        let watcher = lobby
            .watcher_room(player)
            .map_err(|_| "lobby store read failed")?
            == Some(room_id);
        if !member && !watcher {
            return Err("player is not in the selected lobby room".to_owned());
        }
        let ticket = self.session_ticket_for_guid(guid);
        let arena = self.guid_arena(guid).filter(|arena_id| {
            self.rooms
                .get(*arena_id)
                .and_then(crate::arena::ArenaRoom::lobby_room_id)
                == Some(room_id)
        });
        if let Some(arena_id) = arena
            && self.arena_contains_guid(arena_id, guid)
        {
            let _ = self.kick_member(arena_id, guid);
        }
        if let Some(lobby) = self.lobby.as_ref() {
            lobby
                .leave_watcher(player)
                .map_err(|_| "lobby watcher cleanup failed")?;
            lobby
                .leave_room(player)
                .map_err(|_| "lobby member cleanup failed")?;
        }
        if let Some(ticket) = ticket {
            self.deliver(ticket, vec![crate::capture_spectator::encode_room_left()])
                .map_err(|_| "lobby kick notification failed")?;
            self.capture_spectators.remove(&ticket);
            if let Some(Some(game)) = self.game_sessions.get_mut(&ticket) {
                game.lobby_room_return = None;
            }
        }
        self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_BACK_TO_LOBBY,
            None,
        )
        .map_err(|_| "lobby room update failed")?;
        Ok("lobby_kicked")
    }

    fn delete_lobby_room(&mut self, room_id: u64) -> Result<&'static str, String> {
        if crate::lobby_rooms::find_room(room_id).is_some() {
            return Err("fixed system room cannot be deleted".to_owned());
        }
        let Some(lobby) = self.lobby.as_ref() else {
            return Err("lobby store unavailable".to_owned());
        };
        let snapshot = lobby
            .snapshot(room_id)
            .map_err(|_| "lobby store read failed")?
            .ok_or("room not found")?;
        let mut guids = snapshot.members;
        guids.extend(snapshot.watchers);
        guids.sort_unstable();
        guids.dedup();
        for guid in guids {
            let player = PlayerId::from_i64(guid as i64);
            let ticket = self.session_ticket_for_guid(guid);
            let arena = self.guid_arena(guid).filter(|arena_id| {
                self.rooms
                    .get(*arena_id)
                    .and_then(crate::arena::ArenaRoom::lobby_room_id)
                    == Some(room_id)
            });
            if let Some(arena_id) = arena
                && self.arena_contains_guid(arena_id, guid)
            {
                let _ = self.kick_member(arena_id, guid);
            }
            if let Some(lobby) = self.lobby.as_ref() {
                lobby
                    .leave_watcher(player)
                    .map_err(|_| "lobby watcher cleanup failed")?;
                lobby
                    .leave_room(player)
                    .map_err(|_| "lobby member cleanup failed")?;
            }
            if let Some(ticket) = ticket {
                let _ = self.deliver(ticket, vec![crate::capture_spectator::encode_room_left()]);
                self.capture_spectators.remove(&ticket);
                if let Some(Some(game)) = self.game_sessions.get_mut(&ticket) {
                    game.lobby_room_return = None;
                }
            }
        }
        let connection =
            rusqlite::Connection::open(self.store.path()).map_err(|_| "lobby store open failed")?;
        connection
            .execute(
                "DELETE FROM lobby_custom_rooms WHERE room_id = ?1",
                rusqlite::params![room_id as i64],
            )
            .map_err(|_| "lobby room record cleanup failed")?;
        connection
            .execute(
                "DELETE FROM lobby_pending_joins WHERE room_id = ?1",
                rusqlite::params![room_id as i64],
            )
            .map_err(|_| "lobby pending join cleanup failed")?;
        self.broadcast_room_state(
            room_id,
            crate::capture_spectator::ROOM_SYNC_ON_BACK_TO_LOBBY,
            None,
        )
        .map_err(|_| "lobby room update failed")?;
        Ok("lobby_room_deleted")
    }

    fn live_force_spectate(&mut self, command: &AdminCommand) -> Result<&'static str, String> {
        let actor = command
            .payload
            .get("admin_id")
            .or_else(|| command.payload.get("actor_id"))
            .and_then(extra_u64)
            .or_else(|| command.actor.as_ref().and_then(command_guid))
            .ok_or("missing administrator id")?;
        let target = command_guid(&command.payload);
        let room_id = command
            .payload
            .get("room_id")
            .and_then(extra_u64)
            .or_else(|| target.and_then(|target| self.find_room_for_guid(target)))
            .ok_or("missing room id")?;
        let ticket = self
            .session_ticket_for_guid(actor)
            .ok_or("administrator is not online")?;
        self.force_spectate(actor, target, room_id, ticket)
    }

    /// Shared forced-spectator body. `ticket` is the observing session, which
    /// a Game1000 handler already owns even while its session slot is
    /// temporarily taken for the request.
    fn force_spectate(
        &mut self,
        actor: u64,
        target: Option<u64>,
        room_id: crate::arena::RoomId,
        ticket: [u8; 32],
    ) -> Result<&'static str, String> {
        let (status, frames) = self.force_spectate_frames(actor, target, room_id, ticket)?;
        self.deliver(ticket, frames)
            .map_err(|_| "failed to deliver spectator frames")?;
        Ok(status)
    }

    /// Produce the forced-spectator frames without enqueuing them. Game1000
    /// runs while its own session slot is temporarily taken for the handler,
    /// so the operator's frames are returned to the caller instead.
    fn force_spectate_frames(
        &mut self,
        actor: u64,
        target: Option<u64>,
        room_id: crate::arena::RoomId,
        ticket: [u8; 32],
    ) -> Result<(&'static str, Vec<Vec<u8>>), String> {
        let in_room = self
            .rooms
            .get(room_id)
            .is_some_and(|room| room.members.contains_key(&ticket));
        if !in_room {
            let lobby_room = self
                .rooms
                .get(room_id)
                .and_then(crate::arena::ArenaRoom::lobby_room_id);
            if let Some(lobby_room) = lobby_room {
                if let Some(lobby) = self.lobby.as_ref() {
                    lobby
                        .enter_watcher(PlayerId::from_i64(actor as i64), lobby_room)
                        .map_err(|_| "failed to enter room watcher")?;
                }
                if let Some(state) = self
                    .room_state_info(lobby_room)
                    .map_err(|_| "failed to read room state")?
                {
                    return Ok((
                        "watcher_joined",
                        vec![
                            crate::capture_spectator::encode_join_room_success(&state)
                                .map_err(|_| "failed to encode room state")?,
                            crate::capture_spectator::encode_room_member_status(&state),
                            crate::capture_spectator::encode_sync_room_info(
                                crate::capture_spectator::ROOM_SYNC_ON_BACK_ROOM,
                                &state,
                            )
                            .map_err(|_| "failed to encode room sync")?,
                        ],
                    ));
                }
                return Ok(("watcher_joined", Vec::new()));
            }
            return Err("administrator is not in the target arena".to_owned());
        }
        let targets = self
            .rooms
            .get(room_id)
            .map(|room| crate::capture_spectator::observe_targets(room, actor))
            .unwrap_or_default();
        let chosen = target
            .and_then(|target| targets.iter().find(|entry| entry.0 == target).cloned())
            .or_else(|| targets.first().cloned());
        let mut frames = Vec::new();
        if let Some((target, name)) = chosen {
            if !self.capture_spectators.contains(&ticket) {
                self.capture_spectators.insert(ticket, room_id, target);
            }
            frames.push(
                self.set_room_spectator_target(&ticket, room_id, target, &name)
                    .map_err(|_| "failed to set spectator target")?,
            );
        } else {
            self.capture_spectators.insert(ticket, room_id, 0);
            if let Some(member) = self
                .rooms
                .get_mut(room_id)
                .and_then(|room| room.members.get_mut(&ticket))
            {
                member.participation = crate::arena::Participation::Observing(0);
            }
        }
        frames.push(crate::capture_spectator::encode_set_is_spectator(true));
        frames.push(crate::capture_spectator::encode_observe_start(true, false));
        frames.push(crate::arena_messages::toggle_simulate(0, false));
        frames.push(crate::capture_spectator::encode_observe_list(
            &targets.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        ));
        Ok(("spectating", frames))
    }

    fn kick_member(
        &mut self,
        room_id: crate::arena::RoomId,
        guid: u64,
    ) -> Result<&'static str, String> {
        let ticket = self
            .rooms
            .get(room_id)
            .and_then(|room| {
                room.members
                    .iter()
                    .find(|(_, member)| member.player.id.get() as u64 == guid)
                    .map(|(ticket, _)| *ticket)
            })
            .ok_or("player is not in the arena room")?;
        let _ = self.leave_arena_services(guid, room_id);
        let recipients = self.rooms.leave(room_id, ticket);
        let body = crate::arena_messages::delete_entity(guid);
        for recipient in recipients {
            let _ = self.deliver(recipient, vec![body.clone()]);
        }
        let _ = self.deliver(ticket, vec![body]);
        self.capture_spectators.remove(&ticket);
        if let Some(mode) = self.mode_matches.get_mut(&room_id) {
            mode.remove(guid);
        }
        if let Some(Some(game)) = self.game_sessions.get_mut(&ticket) {
            game.arena = None;
            game.leaving_arena = false;
            game.retired_combat = None;
            game.pk_1201_handoff = None;
        }
        Ok("kicked")
    }

    fn find_room_for_guid(&self, guid: u64) -> Option<crate::arena::RoomId> {
        self.rooms.ids().into_iter().find(|room_id| {
            self.rooms.get(*room_id).is_some_and(|room| {
                room.members
                    .values()
                    .any(|member| member.player.id.get() as u64 == guid)
            })
        })
    }

    fn publish_live_snapshot(&mut self) {
        let social_events = self
            .social
            .as_mut()
            .map(crate::social::SocialHub::drain_chat_events)
            .unwrap_or_default();
        for event in social_events {
            self.live.push_chat(event);
        }
        for event in self.arena_chat.drain_chat_events() {
            self.live.push_chat(event);
        }
        if !self.live.enabled() {
            return;
        }
        let players_total = self
            .store
            .player_counts()
            .map(|counts| counts.0)
            .unwrap_or(0);
        let mut online_players = Vec::new();
        let mut online_guids = BTreeSet::new();
        for (ticket, session) in &self.game_sessions {
            let Some(session) = session.as_ref() else {
                continue;
            };
            if session.disconnected_at.is_some() {
                continue;
            }
            let guid = session.player.get() as u64;
            online_guids.insert(guid);
            let name = self
                .store
                .load(session.player)
                .map(|player| player.name)
                .unwrap_or_default();
            let room_id = session.arena.and_then(|room_id| {
                self.rooms
                    .get(room_id)
                    .is_some_and(|room| room.members.contains_key(ticket))
                    .then_some(room_id)
            });
            online_players.push(serde_json::json!({
                "player_id": guid,
                "id": guid,
                "name": name,
                "room_id": room_id,
            }));
        }
        let mut rooms = Vec::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get(room_id) else {
                continue;
            };
            let mut members = Vec::new();
            let mut player_ids = Vec::new();
            for member in room.members.values() {
                let guid = member.player.id.get() as u64;
                player_ids.push(guid);
                let hp: u32 = member
                    .health
                    .values()
                    .map(|block| u32::from(block.hp))
                    .sum();
                members.push(serde_json::json!({
                    "guid": guid,
                    "id": guid,
                    "name": member.player.name,
                    "team": room.combat_teams.get(&guid).copied().unwrap_or(0),
                    "entered": member.entered,
                    "hp": hp,
                    "pos": member.snapshot.pos,
                }));
            }
            for guid in room.bots.guids() {
                let Some(actor) = room.bots.actor(guid) else {
                    continue;
                };
                let hp: u32 = room
                    .bots
                    .health(guid)
                    .into_iter()
                    .flat_map(|health| health.values())
                    .map(|block| u32::from(block.hp))
                    .sum();
                members.push(serde_json::json!({
                    "guid": guid,
                    "id": guid,
                    "name": format!("bot-{guid}"),
                    "team": room.combat_teams.get(&guid).copied().unwrap_or(0),
                    "entered": true,
                    "hp": hp,
                    "pos": actor.snapshot().pos,
                    "bot": true,
                }));
            }
            rooms.push(serde_json::json!({
                "room_id": room_id,
                "id": room_id,
                "code": room_id.to_string(),
                "kind": "match",
                "match_type": room.match_type,
                "scene": room.scene_id(),
                "mode": if room.lobby_room_id.is_some() { "lobby" } else { "match" },
                "player_ids": player_ids,
                "members": members,
            }));
        }
        let online = online_guids.len() as u64;
        let invites = self
            .client
            .as_ref()
            .and_then(|client| client.recent_invites(50).ok())
            .unwrap_or_default();
        self.live
            .write_snapshot(players_total, online, online_players, rooms, invites);
    }

    /// Magazine recovery is owner-side state: Game346 only reports spending a
    /// round, so the recovering count has to reach the client as Game1048 or
    /// the grenade launcher shows an empty magazine after its first shot.
    fn tick_skill_ammunition(&mut self) -> Result<(), IdentityError> {
        self.tick_skill_ammunition_at(Instant::now())
    }

    fn tick_skill_ammunition_at(&mut self, now: Instant) -> Result<(), IdentityError> {
        let mut deliveries = Vec::new();
        let combat = &self.config.combat;
        for room_id in self.rooms.ids() {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            for (ticket, member) in room.members.iter_mut() {
                if !member.entered || member.dismantled {
                    continue;
                }
                let garage = crate::blueprints::garage_mode(member.plan.id);
                let fuel_blocks: BTreeMap<u64, crate::arena::combat::SkillConfig> = member
                    .plan
                    .plan
                    .iter()
                    .filter_map(|block| {
                        combat
                            .weapon(
                                garage,
                                block,
                                crate::arena::combat::EquipmentControl::Player,
                            )
                            .map(|weapon| (block.id, weapon.config))
                    })
                    .collect();
                for (block, state) in member.skills.iter_mut() {
                    if let Some(body) = state.recover_ammunition(now, *block) {
                        deliveries.push((*ticket, body));
                    }
                    if let Some(body) = fuel_blocks
                        .get(block)
                        .and_then(|config| state.tick_fuel(config, now, *block))
                    {
                        deliveries.push((*ticket, body));
                    }
                }
            }
        }
        for (ticket, body) in deliveries {
            self.deliver(ticket, vec![body])?;
        }
        Ok(())
    }

    /// Publish the ultimate-shield energy ledger: regen while closed, the
    /// 8/s drain while open, and the forced 303 at depletion. The frame goes
    /// to every entered member of the room because Game303 is an observer
    /// state as well as the owner HUD value.
    fn tick_ultimate_shields(&mut self) -> Result<(), IdentityError> {
        let now = std::time::Instant::now();
        let mut deliveries: Vec<([u8; 32], Vec<Vec<u8>>)> = Vec::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let frames = crate::arena::combat::tick_ultimate_shields(
                room,
                &self.config.combat,
                now,
            );
            if frames.is_empty() {
                continue;
            }
            let bodies: Vec<Vec<u8>> = frames.into_iter().map(|frame| frame.body).collect();
            for (ticket, member) in room.members.iter() {
                if member.entered && !member.dismantled {
                    deliveries.push((*ticket, bodies.clone()));
                }
            }
        }
        for (ticket, bodies) in deliveries {
            if self.game_sessions.contains_key(&ticket) {
                self.deliver(ticket, bodies)?;
            }
        }
        Ok(())
    }

    /// Regenerate every ordinary `海王盾` pool by `SHIELD_RECOVER_RATIO` of its
    /// capacity per second and publish the states that crossed the sync step.
    /// Game303 is an observer state, so the frame reaches the whole room.
    fn tick_ordinary_shields(&mut self, now: Instant) -> Result<(), IdentityError> {
        let seconds = self
            .shield_pool_tick
            .map(|last| now.saturating_duration_since(last).as_secs_f32())
            .unwrap_or(0.0);
        self.shield_pool_tick = Some(now);
        if !seconds.is_finite() || seconds <= 0.0 {
            return Ok(());
        }
        let mut deliveries: Vec<([u8; 32], Vec<Vec<u8>>)> = Vec::new();
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get_mut(room_id) else {
                continue;
            };
            let mut bodies = Vec::new();
            for member in room.members.values_mut() {
                if !member.entered
                    || member.dismantled
                    || member.participation != crate::arena::Participation::Combat
                {
                    continue;
                }
                let blocks: Vec<(u32, u32)> = member
                    .health
                    .iter()
                    .map(|(hash, block)| (*hash, block.block_type))
                    .collect();
                member.shields.sync_blocks(blocks);
                let guid = member.player.id.get() as u64;
                for (block_hash, sync) in member.shields.advance(seconds) {
                    let Some(status) = sync.status else {
                        continue;
                    };
                    bodies.push(crate::arena_messages::combat_sync_shield(
                        guid,
                        block_hash,
                        sync.enabled,
                        status,
                    ));
                }
            }
            for (guid, block_hash, sync) in room.bots.tick_shields(seconds) {
                let Some(status) = sync.status else {
                    continue;
                };
                bodies.push(crate::arena_messages::combat_sync_shield(
                    guid,
                    block_hash,
                    sync.enabled,
                    status,
                ));
            }
            if bodies.is_empty() {
                continue;
            }
            for (ticket, member) in room.members.iter() {
                if member.entered && !member.dismantled {
                    deliveries.push((*ticket, bodies.clone()));
                }
            }
        }
        for (ticket, bodies) in deliveries {
            if self.game_sessions.contains_key(&ticket) {
                self.deliver(ticket, bodies)?;
            }
        }
        Ok(())
    }

    fn tick_observers(&mut self) -> Result<(), IdentityError> {
        let mut deliveries = Vec::new();
        let mut spectator_targets = Vec::new();
        for room_id in self.rooms.ids() {
            let mut room_watchers: std::collections::BTreeSet<_> = self
                .capture_spectators
                .tickets_for_room(room_id)
                .into_iter()
                .collect();
            if let Some(lobby_room_id) = self
                .rooms
                .get(room_id)
                .and_then(crate::arena::ArenaRoom::lobby_room_id)
                && let Some(lobby) = self.lobby.as_ref()
            {
                for guid in lobby.watchers(lobby_room_id).unwrap_or_default() {
                    if let Some(ticket) = self.session_ticket_for_guid(guid) {
                        room_watchers.insert(ticket);
                    }
                }
            }
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let mode = matches!(room.match_type(), 600 | 602 | 603 | 604)
                .then(|| self.mode_matches.get(&room_id))
                .flatten();
            let observers: Vec<_> = room
                .members
                .iter()
                .filter_map(|(ticket, member)| match member.participation {
                    crate::arena::Participation::Observing(target) => {
                        Some((*ticket, member.player.id.get() as u64, target))
                    }
                    _ => None,
                })
                .collect();
            for (ticket, observer, target) in observers {
                let targets = Self::observe_targets(room, observer, mode);
                if targets.iter().any(|entry| entry.0 == target) {
                    continue;
                }
                let room_watcher = room_watchers.contains(&ticket);
                let (state, frames) = if let Some((guid, name)) = targets.first() {
                    if room_watcher {
                        spectator_targets.push((ticket, *guid));
                    }
                    let mut frames = vec![
                        crate::arena_messages::observe_target(*guid, name)
                            .map_err(|_| IdentityError::Protocol)?,
                    ];
                    if room_watcher {
                        frames.push(crate::capture_spectator::encode_observe_list(
                            &targets.iter().map(|entry| entry.0).collect::<Vec<_>>(),
                        ));
                    }
                    (crate::arena::Participation::Observing(*guid), frames)
                } else if room_watcher {
                    (
                        crate::arena::Participation::Observing(0),
                        vec![crate::capture_spectator::encode_observe_list(&[])],
                    )
                } else {
                    (
                        crate::arena::Participation::Choosing,
                        vec![
                            crate::arena_messages::observe_end(),
                            crate::arena_messages::toggle_simulate(0, false),
                            crate::arena_messages::select_combat_blueprint(
                                &[17, 4, 1, 18, 10, 5],
                                0.0,
                            ),
                        ],
                    )
                };
                room.members.get_mut(&ticket).unwrap().participation = state;
                deliveries.push((ticket, frames));
            }
        }
        for (ticket, target) in spectator_targets {
            self.capture_spectators.set_target(&ticket, target);
        }
        for (ticket, frames) in deliveries {
            self.deliver(ticket, frames)?;
        }
        Ok(())
    }

    fn bot_template(&self) -> crate::trial_messages::StaticBlueprintData {
        // Every non-wonder mode uses the same recovered `info_tank_conf` row.
        // The account garage is not a second robot source: it made the same
        // squad change modules and rotations between modes.
        #[cfg(test)]
        if let Some(plan) = &self.bot_template_override {
            return plan.clone();
        }
        crate::arena_bot_runtime::unified_bot_plan(&self.config.combat)
    }

    /// Original `s4` training-scene Game540 captures: four distinct
    /// `info_tank_conf` templates, poses and collision slots.
    const WONDER_TARGETS: &'static [(u32, [f32; 3], [f32; 4], u32)] = &[
        (
            54000,
            [523.0, 88.0, -259.0],
            [0.0, -0.7068251967430115, 0.0, 0.7073883414268494],
            768,
        ),
        (
            54001,
            [523.0, 88.0, -417.0],
            [0.0, -0.7068251967430115, 0.0, 0.7073883414268494],
            512,
        ),
        (
            54002,
            [523.0, 78.0, -575.0],
            [0.0, -0.7068251967430115, 0.0, 0.7073883414268494],
            1024,
        ),
        (
            54003,
            [523.0, 98.0, -733.0],
            [0.0, -0.7068251967430115, 0.0, 0.7073883414268494],
            512,
        ),
    ];

    fn wonder_target_slots() -> Result<Vec<crate::arena_bot_runtime::BotSpawnSlot>, IdentityError> {
        Self::WONDER_TARGETS
            .iter()
            .map(|(type_id, pos, rotation, col_id)| {
                let mut plan = crate::world::recovered_tank_blueprint(*type_id)
                    .ok_or(IdentityError::Protocol)?;
                plan.painting_plans = vec![crate::trial_messages::PaintingData {
                    type_id: 11001,
                    colors: vec![1100101, 1100101, 1100101],
                }];
                Ok(crate::arena_bot_runtime::BotSpawnSlot {
                    plan,
                    pos: *pos,
                    rotation: *rotation,
                    entry: crate::arena_bots::BotRobotEntry {
                        type_id: *type_id,
                        npc_id: 0,
                        team_id: 0,
                        col_id: *col_id,
                        enable_master: 1,
                        enable_team: 0,
                    },
                })
            })
            .collect()
    }

    /// Capture robots in two three-tank teams. The slot entry carries the
    /// native robot `team_id` so the client HUD/hostile relation matches the
    /// mode roster. A real player owns one seat per reservation, so the squad
    /// fills only the lanes that player left free: a pure spectator room still
    /// gets the proven six, and a human joined room never exceeds 3v3.
    fn capture_bot_slots(
        &self,
        room_id: crate::arena::RoomId,
    ) -> Result<Vec<crate::arena_bot_runtime::BotSpawnSlot>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        // The original six-foot row is the only capture robot source. The
        // autonomous skill plan is bound after the private core transform, so
        // the 540 and 1000 frames reference the same final block positions.
        let plan = crate::arena_bot_runtime::unified_bot_plan(&self.config.combat);
        let mode = self.mode_matches.get(&room_id);
        let mut slots = Vec::with_capacity(2 * crate::capture_maps::CAPTURE_LANES.len());
        for team in [modes::BLUE_TEAM, modes::RED_TEAM] {
            let taken = mode
                .map(|mode| mode.capture_human_lanes(team))
                .unwrap_or_default();
            for lane in 0..crate::capture_maps::CAPTURE_LANES.len() {
                if taken.contains(&(lane as u8)) {
                    continue;
                }
                let (pos, rotation) = Self::capture_seat_spawn(room, team, lane as u8)
                    .ok_or(IdentityError::Protocol)?;
                slots.push(crate::arena_bot_runtime::BotSpawnSlot {
                    plan: plan.clone(),
                    pos,
                    rotation,
                    entry: crate::arena_bots::BotRobotEntry {
                        type_id: crate::arena_bot_runtime::ORIGINAL_BOT_TANK_ID,
                        npc_id: 0,
                        team_id: u32::from(team),
                        col_id: self.config.arena_collision_id,
                        enable_master: 0,
                        enable_team: 1,
                    },
                });
            }
        }
        Ok(slots)
    }

    /// Ground-sampled pose of one 3v3 seat from the per-scene position table.
    fn capture_seat_spawn(
        room: &crate::arena::ArenaRoom,
        team: u8,
        lane: u8,
    ) -> Option<([f32; 3], [f32; 4])> {
        let map = crate::capture_maps::map(room.map_scene_id() as u16)?;
        map.spawn_pose(
            team == modes::RED_TEAM,
            usize::from(lane) % crate::capture_maps::CAPTURE_LANES.len(),
            room.geometry.as_deref(),
        )
    }

    /// Seat-reserved pose for one real player. Entry and both native revival
    /// paths resolve the same seat, so a tank never changes lane between them.
    fn capture_seat_pose(
        mode: &modes::ModeMatch,
        room: &crate::arena::ArenaRoom,
        guid: u64,
    ) -> Option<([f32; 3], [f32; 4])> {
        let (team, lane) = mode
            .capture_seat(guid)
            .or_else(|| mode.participant_team(guid).map(|team| (team, 0)))?;
        Self::capture_seat_spawn(room, team, lane)
    }

    /// Same seat pose for callers that only hold the room id.
    fn capture_owner_pose(
        &self,
        room_id: crate::arena::RoomId,
        guid: u64,
    ) -> Option<([f32; 3], [f32; 4])> {
        let room = self.rooms.get(room_id)?;
        if !matches!(room.match_type, 600 | 602 | 603 | 604) {
            return None;
        }
        let mode = self.mode_matches.get(&room_id)?;
        Self::capture_seat_pose(mode, room, guid)
    }

    fn capture_revive_frames(
        &self,
        room_id: crate::arena::RoomId,
        local_team: Option<u8>,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        if !matches!(room.match_type, 600 | 602 | 603 | 604) {
            return Ok(Vec::new());
        }
        let map =
            crate::capture_maps::map(room.map_scene_id() as u16).ok_or(IdentityError::Protocol)?;
        let blue = Self::capture_team_positions(map, false, room.geometry.as_deref())?;
        let red = Self::capture_team_positions(map, true, room.geometry.as_deref())?;
        // `COMBAT_TEAM_RED` is 0 and `COMBAT_TEAM_BLUE` is 1 in share_const.
        let team_revive_index = u8::from(local_team == Some(modes::BLUE_TEAM));
        let mut entries = [(0u32, [0.0; 3]); 6];
        for (index, position) in blue.iter().enumerate() {
            entries[index] = (u32::from(modes::BLUE_TEAM), *position);
            entries[index + 3] = (u32::from(modes::RED_TEAM), red[index]);
        }
        Ok(vec![
            encode_capture_revive_position(&blue, &red, team_revive_index)?,
            encode_capture_revive_sync(&entries)?,
        ])
    }

    fn capture_team_positions(
        map: &crate::capture_maps::CaptureMap,
        red: bool,
        geometry: Option<&crate::arena_geometry::ArenaGeometry>,
    ) -> Result<[[f32; 3]; 3], IdentityError> {
        let mut positions = [[0.0; 3]; 3];
        for (lane, slot) in positions.iter_mut().enumerate() {
            *slot = map
                .spawn_pose(red, lane, geometry)
                .ok_or(IdentityError::Protocol)?
                .0;
        }
        Ok(positions)
    }

    /// Native preparation gates read the same per-scene shield positions as
    /// the rest of the capture position contract.
    fn capture_barrier_poses(
        room: &crate::arena::ArenaRoom,
    ) -> Result<Vec<([f32; 3], [f32; 4])>, IdentityError> {
        let map =
            crate::capture_maps::map(room.map_scene_id() as u16).ok_or(IdentityError::Protocol)?;
        Ok([false, true]
            .into_iter()
            .map(|red| map.shield_pose(red, room.geometry.as_deref()))
            .collect())
    }

    /// Every non-jet block that resolves to an autonomous attack skill becomes
    /// an AI weapon. Range prefers the equipment row, then the emitter action,
    /// then the room's preferred engagement distance.
    fn bot_weapon_specs(
        template: &crate::trial_messages::StaticBlueprintData,
        catalog: &crate::arena::combat::CombatCatalog,
        garage_mode: u32,
        preferred_distance: f32,
    ) -> Vec<crate::arena_bots::BotWeaponSpec> {
        use crate::arena::combat::EquipmentControl;
        let mut weapons = Vec::new();
        for block in &template.plan {
            if weapons
                .iter()
                .any(|weapon: &crate::arena_bots::BotWeaponSpec| {
                    weapon.block_type == block.block_type
                })
            {
                continue;
            }
            let probe = crate::trial_messages::BlueprintBlock {
                id: 0,
                block_type: block.block_type,
                rotation: block.rotation,
                position: block.position.clone(),
            };
            let Some(weapon) =
                catalog.weapon(garage_mode, &probe, EquipmentControl::AutonomousRobot)
            else {
                continue;
            };
            if weapon.config.weapon_component.as_deref() == Some("weapon_jet") {
                continue;
            }
            weapons.push(crate::arena_bot_runtime::bot_weapon_spec(
                block.block_type,
                &weapon,
                catalog,
                preferred_distance,
            ));
        }
        weapons
    }

    fn bot_spawn_policy(
        room: &crate::arena::ArenaRoom,
        template: &crate::trial_messages::StaticBlueprintData,
        catalog: &crate::arena::combat::CombatCatalog,
        garage_mode: u32,
        count: usize,
        collision_id: u32,
        preferred_distance: f32,
        distance_tolerance: f32,
        wonder_targets: bool,
        wonder_slots: Vec<crate::arena_bot_runtime::BotSpawnSlot>,
    ) -> Result<crate::arena_bot_runtime::BotSpawnPolicy, IdentityError> {
        let slots = wonder_slots;
        let template = slots.first().map(|slot| &slot.plan).unwrap_or(template);
        let instantiated = crate::arena::instantiate_blueprint(template);
        let mass = catalog
            .total_mass(garage_mode, &instantiated)
            .map_err(|_| IdentityError::Protocol)?
            .max(1.0);
        let mut weapons =
            Self::bot_weapon_specs(template, catalog, garage_mode, preferred_distance);
        if wonder_targets {
            weapons.clear();
        }
        let spawn_offsets = if wonder_targets {
            // Each original target carries its own absolute scene pose.
            Vec::new()
        } else {
            vec![
                [18.0, 0.0, 14.0],
                [-18.0, 0.0, 14.0],
                [18.0, 0.0, -14.0],
                [-18.0, 0.0, -14.0],
            ]
        };
        let entry =
            slots
                .first()
                .map(|slot| slot.entry)
                .unwrap_or(crate::arena_bots::BotRobotEntry {
                    type_id: crate::arena_bot_runtime::ORIGINAL_BOT_TANK_ID,
                    npc_id: 0,
                    team_id: 0,
                    col_id: collision_id,
                    enable_master: 0,
                    enable_team: 0,
                });
        let mut policy = crate::arena_bot_runtime::BotSpawnPolicy {
            desired_bots: count,
            initial: room.world.initial_snapshot(),
            stationary: wonder_targets,
            pin_entrance_plane: room.geometry.is_none(),
            spawn_offsets,
            entry,
            combat: crate::bot_ai::BotConfig {
                target_mode: crate::bot_ai::TargetMode::Nearest,
                preferred_distance,
                distance_tolerance,
                strafe_flip_ticks: 450,
                aim_hit_ratio: 0.9,
            },
            motion: crate::arena_bots::BotMotionConfig {
                tick_dt: crate::arena::BOT_TICK_SECONDS,
                speed: 120.0,
                turn_rate: 3.0,
            },
            body: crate::arena_geometry::CapsuleBody {
                radius: 5.0,
                half_height: 2.0,
                center_offset_y: 0.0,
            },
            collision: crate::arena_geometry::MotionOptions {
                dt: crate::arena::BOT_TICK_SECONDS,
                vertical_displacement: 0.0,
                ground_probe: 5.0,
                skin: 0.5,
                min_ground_normal_y: 0.5,
            },
            physics: crate::arena_bot_runtime::BotPhysicsPolicy {
                mass,
                gravity: 300.0,
                force_unit: 10.0,
                frames_per_tick: 1,
                jet_burst_ticks: 300,
                jet_rest_ticks: 150,
                jet_local_directions: crate::arena_bot_runtime::jet_local_directions(),
            },
            weapons,
            slots: Vec::new(),
        };
        if room.match_type() == 612 && count > 0 {
            // The shared 18/14 offsets overlap the recovered row-90 hull and
            // the normal player car. Only 612 uses these private candidates;
            // original capture and practice-scene slots remain unchanged.
            let desired = count.min(5usize.saturating_sub(room.members.len()));
            let mut occupied: Vec<_> = room
                .members
                .values()
                .filter(|member| (member.ready || member.entered) && !member.dismantled)
                .map(|member| crate::arena_geometry::MovingTankBody {
                    position: member.snapshot.pos,
                    bounds: crate::arena_geometry::blueprint_collision_bounds(
                        &member.plan,
                        member.snapshot.rotation,
                    ),
                })
                .collect();
            let mut spawn_slots = Vec::with_capacity(desired);
            for guid in room.bots.guids().into_iter().take(desired) {
                let Some(actor) = room.bots.actor(guid) else {
                    eprintln!("612 bot spawn skipped: listed robot has no actor");
                    continue;
                };
                let snapshot = actor.snapshot();
                occupied.push(crate::arena_geometry::MovingTankBody {
                    position: snapshot.pos,
                    bounds: crate::arena_geometry::blueprint_collision_bounds(
                        actor.blueprint(),
                        snapshot.rotation,
                    ),
                });
                spawn_slots.push(crate::arena_bot_runtime::BotSpawnSlot {
                    plan: template.clone(),
                    pos: snapshot.pos,
                    rotation: snapshot.rotation,
                    entry: room.bots.entry(guid).expect("listed robot has an entry"),
                });
            }
            // The final bot transform changes core type and skill bindings but
            // preserves every grid position and rotation used by these bounds.
            let bounds = crate::arena_geometry::blueprint_collision_bounds(
                &instantiated,
                policy.initial.rotation,
            );
            while spawn_slots.len() < desired {
                let Some(snapshot) = crate::arena::choose_hunt_spawn(
                    room.geometry.as_deref(),
                    policy.initial,
                    bounds,
                    &occupied,
                    &policy.spawn_offsets,
                    spawn_slots.len(),
                    crate::arena_geometry::BotGeometryBody {
                        capsule: policy.body,
                        motion: policy.collision,
                    },
                ) else {
                    eprintln!(
                        "612 bot spawn skipped: no separated candidate with sampled scene ground"
                    );
                    break;
                };
                occupied.push(crate::arena_geometry::MovingTankBody {
                    position: snapshot.pos,
                    bounds,
                });
                spawn_slots.push(crate::arena_bot_runtime::BotSpawnSlot {
                    plan: template.clone(),
                    pos: snapshot.pos,
                    rotation: snapshot.rotation,
                    entry: policy.entry,
                });
            }
            policy.desired_bots = spawn_slots.len();
            policy.slots = spawn_slots;
        } else {
            policy.slots = slots;
        }
        Ok(policy)
    }

    /// Keeps robots aligned with the current human count. With one human the
    /// room receives the configured robot squad; a second human reserves the
    /// remaining capacity and the robots are retired.
    fn reconcile_room_bots(
        &mut self,
        room_id: crate::arena::RoomId,
        local: Option<crate::arena::MemberId>,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        self.reconcile_room_bots_at(room_id, local, Instant::now())
    }

    fn reconcile_room_bots_at(
        &mut self,
        room_id: crate::arena::RoomId,
        local: Option<crate::arena::MemberId>,
        now: Instant,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        if self.rooms.get(room_id).is_some_and(|room| {
            room.match_type() == 402
                && (room.cluster_showroom_target.is_some()
                    || identity_cluster_showroom_target::eligible(room, &self.config.combat).is_some())
        }) {
            return self.reconcile_cluster_showroom_target(room_id, local);
        }
        let infinite_target = self.update_infinite_bot_target(room_id, local, now)?;
        let (desired_bots, wonder_targets) =
            self.rooms
                .get(room_id)
                .map(|room| {
                    let target_mode = matches!(room.match_type(), 300 | 301 | 400);
                    let count = match room.match_type() {
                        0 => 0,
                        300 | 301 | 400 => 4,
                        401 | 402 => 0,
                        // User-requested private-server policy: six seats, three
                        // per side. `capture_bot_slots` then removes the seats a
                        // real player reserved, so the room stays 3v3.
                        600 | 602 | 603 | 604 => 6,
                        700..=704 => infinite_target.map_or(0, |(_, count)| count),
                        _ => self.arena_bot_count,
                    };
                    (count, target_mode)
                })
                .unwrap_or((0, false));
        // A zero target still has to remove an already-spawned squad.
        if desired_bots == 0
            && self
                .rooms
                .get(room_id)
                .is_none_or(|room| room.bots.guids().is_empty())
        {
            return Ok(Vec::new());
        }
        let capture_slots = self
            .rooms
            .get(room_id)
            .is_some_and(|room| matches!(room.match_type(), 600 | 602 | 603 | 604));
        let wonder_slots = if capture_slots {
            self.capture_bot_slots(room_id)?
        } else if wonder_targets {
            Self::wonder_target_slots()?
        } else {
            Vec::new()
        };
        let template = wonder_slots
            .first()
            .map(|slot| slot.plan.clone())
            .unwrap_or_else(|| self.bot_template());
        let catalog = &self.config.combat;
        let garage_mode = crate::blueprints::garage_mode(template.id);
        // A capture squad is exactly the free seats of the human reservation.
        let count = if capture_slots {
            wonder_slots.len()
        } else {
            desired_bots
        };
        let collision_id = self.config.arena_collision_id;
        let (report, entry_all, initial_all, initial_added, recipients, blueprint_id, guids) = {
            let Some(room) = self.rooms.get_mut(room_id) else {
                return Ok(Vec::new());
            };
            // Every combat room gets the configured bot squad; only the
            // infinite-arena rule set can end a room. Match types outside the
            // 700 family have no `InfiniteArena`, and they must still spawn
            // bots so a solo player never lands in an empty match.
            if room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
            {
                return Ok(Vec::new());
            }
            let policy = Self::bot_spawn_policy(
                room,
                &template,
                catalog,
                garage_mode,
                if let Some((_, desired)) = infinite_target {
                    desired
                } else if wonder_targets {
                    count
                } else if capture_slots {
                    count
                } else {
                    count.min(room.capacity.saturating_sub(room.members.len()))
                },
                collision_id,
                self.bot_preferred_distance,
                self.bot_distance_tolerance,
                wonder_targets,
                wonder_slots,
            )?;
            let report = if let Some((humans, _)) = infinite_target {
                room.bots.reconcile_infinite_with_changes(
                    humans, room.capacity, &template, catalog, &policy,
                )
            } else {
                room.bots.reconcile_with_changes(room.members.len(), &template, catalog, &policy)
            }.map_err(|error| {
                    eprintln!("arena bot reconcile failed room={room_id}: {error:?}");
                    IdentityError::Protocol
                })?;
            // A fresh robot starts at the scene entrance height; the profile
            // replaces the flat fixture floor so it settles on its own cell.
            // A room with scene triangles has no profile pin: the sweep finds
            // the exported surface on its own.
            let scene_group = (room.world.scene_id() & 0xFF) as u16;
            if room.geometry.is_none() {
                match self.scene_ground.profile(scene_group) {
                    Some(profile) => {
                        if !report.added.is_empty() {
                            room.bots.snap_ground(profile);
                        }
                        room.bots.pin_ground(profile);
                    }
                    // Say it once per robot squad instead of sending the
                    // robots to a copied human height without a trace.
                    None if !report.added.is_empty() => eprintln!(
                        "scene group {scene_group} has no ground profile and no exported triangles; robots keep the human floor"
                    ),
                    None => {}
                }
            }
            let entry_all = room
                .bots
                .entry_frames(&self.config.combat)
                .map_err(|_| IdentityError::Protocol)?;
            let initial_all = room.bots.initial_physics_frames();
            let initial_added = room.bots.initial_physics_frames_for(&report.added);
            for &guid in &report.removed {
                room.invalidate_life(guid);
            }
            if let Some(rules) = room.infinite.as_mut() {
                for &guid in &report.added {
                    rules.add_member(guid, guid, "陪练机器人");
                }
                for &guid in &report.removed {
                    rules.remove_member(guid);
                }
            }
            let recipients = room
                .members
                .iter()
                .filter(|(ticket, member)| member.entered && Some(**ticket) != local)
                .map(|(ticket, _)| *ticket)
                .collect::<Vec<_>>();
            (
                report,
                entry_all,
                initial_all,
                initial_added,
                recipients,
                template.id,
                room.bots.guids(),
            )
        };
        if let Some(mode) = self.mode_matches.get_mut(&room_id) {
            for &guid in &report.removed {
                mode.remove(guid);
            }
            for &guid in &report.added {
                let team = self
                    .rooms
                    .get(room_id)
                    .and_then(|room| room.bots.entry(guid))
                    .map(|entry| entry.team_id as u8)
                    .filter(|team| matches!(*team, modes::BLUE_TEAM | modes::RED_TEAM));
                match team {
                    Some(team) => mode.join_team(guid, team),
                    None => {
                        mode.join(guid);
                    }
                }
            }
        }
        if !report.added.is_empty() {
            eprintln!(
                "arena bots spawned room={room_id} count={} guids={:?} blueprint_id={blueprint_id}",
                report.added.len(),
                guids
            );
        }
        if !report.removed.is_empty() {
            eprintln!(
                "arena bots retired room={room_id} count={} guids={:?}",
                report.removed.len(),
                report.removed
            );
        }
        let removed = report.removed_frames;
        let mut full = removed.clone();
        full.extend(entry_all);
        full.extend(initial_all);
        let mut added = removed.clone();
        if !report.added.is_empty() {
            added.extend(report.added_frames);
            added.extend(initial_added);
        }
        for ticket in recipients {
            let frames = if local.is_some() || infinite_target.is_some() { &added } else { &full };
            if !frames.is_empty() {
                self.deliver(ticket, frames.clone())?;
            }
        }
        Ok(if local.is_some() { full } else { Vec::new() })
    }

    fn tick_bot_rooms(&mut self) -> Result<(), IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        let room_ids: Vec<_> = self
            .rooms
            .ids()
            .into_iter()
            .filter(|room_id| {
                self.rooms.get(*room_id).is_some_and(|room| {
                    !room.bots.guids().is_empty()
                        || !room.bots.projectiles.is_empty()
                        || room.munitions.needs_tick()
                })
            })
            .collect();
        for room_id in room_ids {
            if self
                .mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_preparing_capture)
            {
                continue;
            }
            if self
                .mode_matches
                .get(&room_id)
                .is_some_and(modes::ModeMatch::is_ended)
            {
                continue;
            }
            let mut teams = BTreeMap::new();
            let mut alive = BTreeMap::new();
            if let (Some(mode), Some(room)) =
                (self.mode_matches.get(&room_id), self.rooms.get(room_id))
            {
                for guid in room
                    .members
                    .values()
                    .map(|member| member.player.id.get() as u64)
                    .chain(room.bots.guids())
                {
                    if let Some(team) = mode.participant_team(guid) {
                        teams.insert(guid, team);
                    }
                    if let Some(is_alive) = mode.participant_alive(guid) {
                        alive.insert(guid, is_alive);
                    }
                }
            }
            let catalog = &self.config.combat;
            let objective = self
                .mode_matches
                .get(&room_id)
                .and_then(modes::ModeMatch::capture_objective);
            let (saved, physics, observer_frames, recipients, completed, pickups) = {
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                // Scene 112 is a solo trial without a mode team registry.
                // Keep the towers allied for both target selection and hit checks.
                if room.match_type() == 800 && room.map_scene_id() == 112 {
                    teams.extend(room.bots.guids().into_iter().map(|guid| (guid, 2)));
                    teams.extend(room.members.values().map(|member| (member.player.id.get() as u64, 1)));
                }
                room.combat_teams = teams;
                room.combat_alive = alive;
                // Only an ended infinite-arena rule set stops the robots. A
                // room outside 700-704 has no rule set at all, and its robots
                // must keep ticking or they stay frozen at the spawn offsets.
                if room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                {
                    continue;
                }
                let target_now = Instant::now();
                let enemies: Vec<_> = room
                    .members
                    .values()
                    .filter(|member| {
                        member.entered
                            && !member.dismantled
                            && member.participation == crate::arena::Participation::Combat
                            && bot_targetable_at(
                                room,
                                member.player.id.get() as u64,
                                target_now,
                            )
                    })
                    .map(|member| {
                        let guid = member.player.id.get() as u64;
                        crate::arena_bots::BotEnemy {
                            guid,
                            position: crate::bot_ai::Vec3::new(
                                member.snapshot.pos[0],
                                member.snapshot.pos[1],
                                member.snapshot.pos[2],
                            ),
                            hit_radius: 8.0,
                            collision: crate::arena_geometry::blueprint_collision_bounds(
                                &member.plan,
                                member.snapshot.rotation,
                            ),
                            alive: room.combat_alive.get(&guid).copied().unwrap_or(true)
                                && room
                                    .infinite
                                    .as_ref()
                                    .and_then(|rules| rules.competitor(guid))
                                    .is_none_or(|competitor| competitor.alive),
                        }
                    })
                    .collect();
                // A room with its own scene triangles answers ground, walls
                // and line of sight from that one mesh, so a pinned plane
                // would override the surface the sweep just found. Only the
                // fixture path keeps a profile or the lowest human as its
                // floor.
                if room.geometry.is_none() {
                    match self
                        .scene_ground
                        .profile((room.world.scene_id() & 0xFF) as u16)
                    {
                        Some(profile) => room.bots.pin_ground(profile),
                        None => {
                            let floor = enemies
                                .iter()
                                .map(|enemy| enemy.position.y)
                                .fold(f32::INFINITY, f32::min);
                            if floor.is_finite() {
                                room.bots.pin_floor(floor);
                            }
                        }
                    }
                }
                let scene_geometry = room.geometry.clone();
                let geometry = scene_geometry.as_deref().unwrap_or(&self.arena_geometry);
                let mut completed = crate::arena::volley::advance_bot_projectiles(room, geometry);
                // Authoritative munitions step on the same 30 Hz tick.
                let controlled = self.remote_bombs.collision_proxies(
                    room_id, room, self.mode_matches.get(&room_id), Instant::now(),
                );
                completed.extend(crate::arena::volley::advance_munitions_with_controlled_vehicles(
                    room, geometry, controlled,
                ));
                room.bots.set_match_targets(
                    objective
                        .map(|(position, radius, owner_team)| {
                            crate::arena_bot_runtime::BotObjective {
                                position,
                                radius,
                                owner_team,
                            }
                        })
                        .into_iter()
                        .collect(),
                    room.repair_kit_pickups(now),
                );
                let weapon_now = Instant::now();
                if room.bots.first_stage_npc().is_some() {
                    let points = room.members.values().filter(|member| {
                        member.entered
                            && !member.dismantled
                            && member.participation == crate::arena::Participation::Combat
                    }).map(|member| {
                        let points = member.health.iter()
                            .filter(|(_, block)| block.hp > 0)
                            .map(|(hash, _)| crate::arena::volley::block_world_position(member.snapshot, *hash))
                            .collect();
                        (member.player.id.get() as u64, points)
                    }).collect();
                    room.bots.set_first_stage_aim_points(points);
                }
                let emp_silence = &room.emp_silence;
                let repair_blocks = &room.repair_blocks;
                let tick = room.bots.tick_with_teams_and_effects(
                    &enemies,
                    geometry,
                    catalog,
                    &mut room.next_force_id,
                    &room.combat_teams,
                    |tank, block| emp_silence.is_silenced(tank, block, weapon_now),
                    |tank| repair_blocks.is_blocked(tank, now),
                );
                let mut saved = tick.saved;
                // Terminal mine/drone explosions are native Game349/2176
                // frames built by the munitions encoders.
                saved.append(&mut room.munitions.frames);
                for shot in &tick.shots {
                    let Some(actor) = room.bots.actor(shot.intent.tank_guid) else {
                        continue;
                    };
                    let Some(block) = actor
                        .blueprint()
                        .plan
                        .iter()
                        .find(|block| block.id == shot.intent.block_guid)
                    else {
                        continue;
                    };
                    let Some(weapon) = catalog.weapon(
                        crate::blueprints::garage_mode(actor.blueprint().id),
                        block,
                        crate::arena::combat::EquipmentControl::AutonomousRobot,
                    ) else {
                        continue;
                    };
                    if crate::arena_bot_skill_emitters::classify(block.block_type, &weapon).is_some() {
                        if let Some(frames) = identity_bot_skill_emitters::launch(
                            room, catalog, &weapon, shot.intent, geometry, weapon_now,
                        ) {
                            saved.extend(frames);
                        }
                        continue;
                    }
                    if (4100..=4102).contains(&block.block_type)
                        && weapon.config.weapon_component.as_deref() == Some("weapon_projectile")
                    {
                        let snapshot = actor.snapshot();
                        let block_id = block.id;
                        let grid = <[i16; 3]>::try_from(block.position.as_slice())
                            .ok()
                            .map(crate::arena::combat::grid_position_key);
                        let mut position = grid.map_or(snapshot.pos, |key| {
                            crate::arena::volley::block_world_position(snapshot, key)
                        });
                        let skin_type = grid
                            .and_then(|key| {
                                actor
                                    .blueprint()
                                    .skin_plans
                                    .iter()
                                    .find(|skin| skin.block_hash_list.contains(&key))
                            })
                            .map_or(0, |skin| skin.skin_type);
                        // The native socket is shoot_<barrel index>; its model transform
                        // is not in the recovered catalog. If this block center is
                        // below a known surface, use its visible upper cell boundary.
                        let probe = [
                            position[0],
                            position[1] + crate::arena::volley::BLOCK_SIZE,
                            position[2],
                        ];
                        if let Some(ground) = geometry.ground_under(probe) {
                            if position[1] <= ground {
                                position[1] += crate::arena::volley::BLOCK_SIZE * 0.5;
                                if position[1] <= ground
                                    || geometry.line_of_sight(snapshot.pos, position) != Some(true)
                                {
                                    if let Some(actor) = room.bots.actor_mut(shot.intent.tank_guid)
                                    {
                                        actor.resolve_shot(shot.intent.shot_id, false);
                                    }
                                    continue;
                                }
                            }
                        }
                        let aim = shot.intent.aim_point;
                        let delta = [
                            aim.x - position[0],
                            aim.y - position[1],
                            aim.z - position[2],
                        ];
                        let length = delta.iter().map(|x| x * x).sum::<f32>().sqrt();
                        let weapon_type = weapon.weapon_type_id;
                        let speed = weapon.config.muzzle_velocity.unwrap_or(150.0);
                        let range = weapon.config.max_distance.unwrap_or(500.0);
                        let action = weapon.config.emitter_action_id();
                        if length > 0.0 && speed > 0.0 && range > 0.0 && action.is_some() {
                            let velocity = delta.map(|x| x * (speed / length));
                            let action = action.unwrap();
                            let launch = crate::arena::volley::fire_bot_munition_with_visual(
                                room,
                                catalog,
                                &weapon.config,
                                shot.intent,
                                block_id,
                                weapon_type,
                                position,
                                [aim.x, aim.y, aim.z],
                                snapshot.frame_cnt,
                                skin_type,
                            );
                            if let Ok((_, Some((create, initial_pose)))) = launch {
                                // Game1020 would create a second, locally simulated shell.
                                saved.extend([create, initial_pose]);
                                continue;
                            }
                            saved.push(
                                crate::arena_messages::projectile_fire(
                                    shot.intent.tank_guid,
                                    weapon_type,
                                    action,
                                    block_id,
                                    position,
                                    velocity,
                                )
                                .map_err(|_| IdentityError::Protocol)?,
                            );
                            if let Err(field) = launch {
                                if !room.munitions.blocked.contains_key(&weapon_type) {
                                    eprintln!(
                                        "bot munition blocked weapon={weapon_type} block={block_id} missing={field}; keeping predicted ballistics"
                                    );
                                }
                                room.munitions.block(weapon_type, field);
                                room.bots.projectiles.push(
                                    crate::arena_bot_runtime::BotProjectile {
                                        intent: shot.intent,
                                        weapon_type,
                                        damage: weapon
                                            .config
                                            .damage
                                            .unwrap_or(crate::arena::combat::BOT_GRENADE_DAMAGE),
                                        position,
                                        velocity,
                                        remaining: range / speed,
                                    },
                                );
                            }
                        } else if let Some(actor) = room.bots.actor_mut(shot.intent.tank_guid) {
                            actor.resolve_shot(shot.intent.shot_id, false);
                        }
                        continue;
                    }
                    if weapon.config.weapon_component.as_deref() != Some("weapon_auto_shoot") {
                        continue;
                    }
                    if room.bots.first_stage_npc() == Some(shot.intent.tank_guid)
                        && block.block_type == 1_004_021
                    {
                        // Its real body is already in the room projectile
                        // queue. Do not publish a core hit before collision.
                        continue;
                    }
                    let health = room
                        .members
                        .values()
                        .find(|member| member.player.id.get() as u64 == shot.intent.target_guid)
                        .map(|member| &member.health)
                        .or_else(|| room.bots.health(shot.intent.target_guid));
                    let Some(health) = health else {
                        continue;
                    };
                    let key = health
                        .iter()
                        .find(|(_, block)| {
                            block.hp > 0 && crate::arena::combat::is_core(block.block_type)
                        })
                        .or_else(|| health.iter().find(|(_, block)| block.hp > 0))
                        .map(|(key, _)| *key);
                    if let Some(key) = key {
                        let weapons = BTreeSet::from([shot.intent.block_guid]);
                        let targets = room
                            .infinite
                            .as_ref()
                            .map(|rules| {
                                let is_alive =
                                    |guid| rules.competitor(guid).is_some_and(|entry| entry.alive);
                                let mut targets: BTreeSet<u64> = room
                                    .members
                                    .values()
                                    .filter(|member| {
                                        member.entered
                                            && member.participation
                                                == crate::arena::Participation::Combat
                                    })
                                    .map(|member| member.player.id.get() as u64)
                                    .filter(|guid| is_alive(*guid))
                                    .collect();
                                targets.extend(room.bots.guids().into_iter().filter(|guid| {
                                    is_alive(*guid)
                                        && room
                                            .bots
                                            .actor(*guid)
                                            .is_some_and(|actor| actor.is_alive())
                                }));
                                targets
                            })
                            .unwrap_or_default();
                        let serial = room.volleys.issue(
                            shot.intent.tank_guid,
                            weapons.clone(),
                            targets,
                            Some(shot.intent.shot_id.0),
                        );
                        saved.push(
                            crate::arena::volley::marker(
                                shot.intent.tank_guid,
                                shot.intent.target_guid,
                                u64::from(key),
                                0,
                                serial,
                                &weapons,
                            )
                            .map_err(|_| IdentityError::Protocol)?,
                        );
                        saved.push(crate::arena_bot_runtime::auto_gun_performance(
                            shot.intent.tank_guid,
                            shot.intent.target_guid,
                            u64::from(key),
                            0,
                        ));
                    }
                }
                let recipients = room
                    .members
                    .iter()
                    .filter(|(_, member)| member.entered)
                    .map(|(ticket, member)| (*ticket, member.player.id.get() as u64))
                    .collect::<Vec<_>>();
                (
                    saved,
                    tick.physics,
                    std::mem::take(&mut room.munitions.observer_frames),
                    recipients,
                    completed,
                    tick.pickup_requests,
                )
            };
            for request in pickups {
                self.handle_bot_pickup(room_id, request, now)?;
            }
            for (ticket, recipient) in recipients {
                let mut frames = saved.clone();
                frames.extend(physics.iter().cloned());
                frames.extend(
                    observer_frames
                        .iter()
                        .filter(|(owner, _)| *owner != recipient)
                        .map(|(_, body)| body.clone()),
                );
                if !frames.is_empty() {
                    self.deliver(ticket, frames)?;
                }
            }
            for (shell, target) in completed {
                self.settle_bot_shell(room_id, shell, target)?;
            }
        }
        Ok(())
    }

    /// Settle one claimed bot shell: filter dead targets, apply the weapon
    /// row's damage to the block the shell actually reached, and broadcast the
    /// native Game301/302 feedback plus the death flow.
    fn settle_bot_shell(
        &mut self,
        room_id: crate::arena::RoomId,
        shell: crate::arena::volley::BotShellHit,
        target: Option<(u64, u32)>,
    ) -> Result<Option<(u32, u16, u16)>, IdentityError> {
        let mode_active = self.mode_matches.contains_key(&room_id);
        let target = target.filter(|(guid, _)| {
            self.mode_matches
                .get(&room_id)
                .and_then(|mode| mode.participant_alive(*guid))
                .unwrap_or(true)
                && self
                    .rooms
                    .get(room_id)
                    .and_then(|room| room.infinite.as_ref())
                    .and_then(|rules| rules.competitor(*guid))
                    .is_none_or(|entry| entry.alive)
        });
        // A body and a native witness describe the same shot. Whichever
        // applies first owns the damage; the other must stay a replay.
        let settled_by_witness = self
            .rooms
            .get(room_id)
            .is_some_and(|room| {
                room.volleys
                    .shot_settled(shell.intent.tank_guid, shell.intent.shot_id.0)
            });
        let target = if settled_by_witness {
            None
        } else {
            target
        };
        if let Some(target) = target
            && let Some(room) = self.rooms.get(room_id)
            && let Some(hit) = self.remote_bombs.settle_shell_hit(
                room_id, room, self.mode_matches.get(&room_id), &shell, target,
                &self.config.combat, Instant::now(),
            )
        {
            if let Some(room) = self.rooms.get_mut(room_id) {
                room.volleys.settle_shot(shell.intent.tank_guid, shell.intent.shot_id.0);
                if let Some(actor) = room.bots.actor_mut(shell.intent.tank_guid) {
                    actor.resolve_shot(shell.intent.shot_id, true);
                }
            }
            for frame in hit.frames {
                self.broadcast_room(room_id, frame, None)?;
            }
            return Ok(Some((hit.block_hash, hit.before_hp, hit.after_hp)));
        }
        let hit = if let Some((target, key)) = target {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            room.resolve_shell_hit(&shell, (target, key), mode_active, &self.config.combat)
        } else {
            None
        };
        if hit.is_some()
            && let Some(room) = self.rooms.get_mut(room_id)
        {
            room.volleys
                .settle_shot(shell.intent.tank_guid, shell.intent.shot_id.0);
        }
        if let Some(actor) = self
            .rooms
            .get_mut(room_id)
            .and_then(|room| room.bots.actor_mut(shell.intent.tank_guid))
        {
            // The witness already applied this shot's damage, so the body is a
            // replay rather than a miss for the robot's aim statistics.
            actor.resolve_shot(shell.intent.shot_id, hit.is_some() || settled_by_witness);
        }
        let applied = hit
            .as_ref()
            .map(|outcome| (outcome.block_hash, outcome.before_hp, outcome.after_hp));
        if let Some(outcome) = hit {
            if shell.weapon_type == 1_004_021
                && self.rooms.get(room_id).is_some_and(|room| {
                    room.bots.first_stage_npc() == Some(shell.intent.tank_guid)
                })
                && let Some((target, key)) = target
            {
                let performance = crate::arena_bot_runtime::auto_gun_performance(
                    shell.intent.tank_guid, target, u64::from(key), 0,
                );
                self.broadcast_room(room_id, performance, None)?;
            }
            let now = unix_millis()? as f64 / 1000.0;
            let tick = self.room_hit_tick(
                room_id,
                outcome,
                crate::arena_infinite::DamageSource::shot_by(
                    shell.intent.tank_guid,
                    shell.weapon_type,
                ),
                now,
            )?;
            self.apply_arena_tick(room_id, None, tick)?;
            if let (Some(mode), Some(room)) =
                (self.mode_matches.get(&room_id), self.rooms.get_mut(room_id))
            {
                for (guid, alive) in &mut room.combat_alive {
                    if let Some(current) = mode.participant_alive(*guid) {
                        *alive = current;
                    }
                }
            }
        }
        Ok(applied)
    }

    /// Native team/HUD roster for the 3v3 capture rows. Game500/501 establish
    /// teammate identity and the hostile module; 503/504/505/509 seed the HUD
    /// state, health, position and load values. Game502 has no client handler
    /// in this build.
    /// Only 600/604 use this, so other modes keep their existing frames.
    ///
    /// Game500 `c_game_team_init` writes `tank_hero.game_team` for every guid
    /// in its array, so it is built per recipient: broadcasting both teams
    /// would leave every real player on the last team. Game501/503/504/505/509
    /// only feed the local team panel. Game1312 still carries both teams for
    /// friend/foe resolution, plus `data[str(guid)]["name"]` for the enemy
    /// title.
    fn team_init_frames(
        &self,
        room_id: crate::arena::RoomId,
        recipient: crate::arena::MemberId,
    ) -> Result<Vec<Vec<u8>>, IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        if !matches!(room.match_type(), 600 | 602 | 603 | 604) {
            return Ok(Vec::new());
        }
        let Some(mode) = self.mode_matches.get(&room_id) else {
            return Ok(Vec::new());
        };
        let local = room
            .members
            .get(&recipient)
            .ok_or(IdentityError::WrongPhase)?;
        let local_guid = local.player.id.get() as u64;
        let mut guids: Vec<u64> = room
            .members
            .values()
            .filter(|member| {
                member.entered
                    && matches!(
                        member.participation,
                        crate::arena::Participation::Choosing | crate::arena::Participation::Combat
                    )
            })
            .map(|member| member.player.id.get() as u64)
            .chain(room.bots.guids())
            .collect();
        guids.sort_unstable();
        let team_members = |team: u8| -> Vec<u64> {
            guids
                .iter()
                .copied()
                .filter(|guid| mode.participant_team(*guid) == Some(team))
                .collect()
        };
        let mut frames = Vec::new();
        let local_team = mode.participant_team(local_guid).or_else(|| {
            self.capture_spectators
                .get(&recipient)
                .map(|entry| entry.target)
                .filter(|target| *target != 0)
                .and_then(|target| mode.participant_team(target))
        });
        if let Some(local_team) = local_team {
            let members = team_members(local_team);
            if !members.is_empty() {
                frames.push(crate::arena_messages::encode_game_team_init(
                    room.match_type(),
                    u32::from(local_team),
                    &members,
                ));
                for (index, guid) in members.iter().copied().enumerate() {
                    let index = index as u8;
                    if let Some(member) = room
                        .members
                        .values()
                        .find(|member| member.player.id.get() as u64 == guid)
                    {
                        frames.push(
                            crate::arena_messages::encode_game_team_member_name(
                                index,
                                member.player.name.as_bytes(),
                            )
                            .map_err(|_| IdentityError::Protocol)?,
                        );
                        frames.push(crate::arena_messages::encode_game_team_member_online_state(
                            index, 0,
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_weight(
                            index,
                            crate::arena_messages::recovered_plan_weight(&member.plan),
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_health_state(
                            index,
                            u8::from(!mode.participant_alive(guid).unwrap_or(true)),
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_pos(
                            index,
                            member.snapshot.pos,
                            quaternion_yaw(member.snapshot.rotation),
                        ));
                    } else if let Some(actor) = room.bots.actor(guid) {
                        frames.push(
                            crate::arena_messages::encode_game_team_member_name(
                                index,
                                actor.name(),
                            )
                            .map_err(|_| IdentityError::Protocol)?,
                        );
                        frames.push(crate::arena_messages::encode_game_team_member_online_state(
                            index, 0,
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_weight(
                            index,
                            crate::arena_messages::recovered_plan_weight(actor.blueprint()),
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_health_state(
                            index,
                            u8::from(!mode.participant_alive(guid).unwrap_or(true)),
                        ));
                        frames.push(crate::arena_messages::encode_game_team_member_pos(
                            index,
                            actor.snapshot().pos,
                            quaternion_yaw(actor.snapshot().rotation),
                        ));
                    }
                }
            }
        }
        let mut roster = Vec::with_capacity(2);
        let mut names: Vec<(u64, &[u8])> = Vec::new();
        for team in [modes::BLUE_TEAM, modes::RED_TEAM] {
            let members = team_members(team);
            if members.is_empty() {
                continue;
            }
            for guid in &members {
                if let Some(member) = room
                    .members
                    .values()
                    .find(|member| member.player.id.get() as u64 == *guid)
                {
                    names.push((*guid, member.player.name.as_bytes()));
                } else if let Some(actor) = room.bots.actor(*guid) {
                    names.push((*guid, actor.name()));
                }
            }
            roster.push((team, members));
        }
        if !roster.is_empty() {
            frames.push(
                crate::arena_messages::encode_team_info_sync(&roster, &names)
                    .map_err(|_| IdentityError::Protocol)?,
            );
        }
        Ok(frames)
    }

    /// Splits arena frames into the local member's list and per-member
    /// deliveries. A guid that is not an entered member is dropped.
    fn split_arena_frames(
        room: &crate::arena::ArenaRoom,
        frames: Vec<crate::arena_infinite::ArenaFrame>,
        local: Option<crate::arena::MemberId>,
    ) -> (ArenaOwnFrames, ArenaDeliveries) {
        let mut own = Vec::new();
        let mut others: BTreeMap<crate::arena::MemberId, Vec<Vec<u8>>> = BTreeMap::new();
        for frame in frames {
            let targets: Vec<crate::arena::MemberId> = match frame.to {
                None => room
                    .members
                    .iter()
                    .filter(|(_, member)| member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect(),
                Some(guid) => room
                    .members
                    .iter()
                    .filter(|(_, member)| member.entered && member.player.id.get() as u64 == guid)
                    .map(|(ticket, _)| *ticket)
                    .collect(),
            };
            for ticket in targets {
                if Some(ticket) == local {
                    own.push(frame.body.clone());
                } else {
                    others.entry(ticket).or_default().push(frame.body.clone());
                }
            }
        }
        (own, others.into_iter().collect())
    }

    fn tick_room_vehicle_copies(&mut self, now: Instant) -> Result<(), IdentityError> {
        for room_id in self.rooms.ids() {
            let Some(room) = self.rooms.get_mut(room_id) else { continue; };
            let mut copies = std::mem::take(&mut room.copy_tanks);
            let copying: Vec<_> = room.members.iter().filter_map(|(&ticket, member)| {
                copies.is_active(ticket).then_some((ticket, member.player.id.get() as u64))
            }).collect();
            let frames = copies.tick(room, &self.config.combat, now);
            let finished: Vec<_> = copying.into_iter().filter_map(|(ticket, owner)| {
                (!copies.is_active(ticket)).then_some((ticket, owner))
            }).collect();
            let gravity = copies.take_gravity_outputs();
            room.copy_tanks = copies;
            let frames = frames.map_err(|error| {
                eprintln!("vehicle copy tick in room {room_id} failed: {error:?}");
                IdentityError::Protocol
            })?;
            let (_, others) = Self::split_arena_frames(room, frames, None);
            for (ticket, frames) in others {
                self.deliver(ticket, frames)?;
            }
            for output in gravity {
                self.deliver_gravity_output(room_id, None, None, now, output)?;
            }
            for (ticket, owner) in finished {
                if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                    pending.remove(&ticket);
                }
                for body in self.remove_room_buffs_for_source(room_id, owner) {
                    self.broadcast_room(room_id, body, None)?;
                }
            }
        }
        Ok(())
    }

    fn game_restore_vehicle_copy(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else { return Ok(Vec::new()); };
        self.restore_vehicle_copy(room_id, game.ticket)
    }

    fn restore_vehicle_copy(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(room) = self.rooms.get_mut(room_id) else { return Ok(Vec::new()); };
        if !room.copy_tanks.is_active(ticket) {
            return Ok(Vec::new());
        }
        let owner = room.members.get(&ticket).map(|member| member.player.id.get() as u64);
        let mut copies = std::mem::take(&mut room.copy_tanks);
        let now = Instant::now();
        let frames = copies.restore(
            room, &self.config.combat, ticket,
            identity_copy_tank::CopyEnd::Manual, now,
        );
        let gravity = copies.take_gravity_outputs();
        room.copy_tanks = copies;
        let frames = frames.map_err(|error| {
            eprintln!("vehicle copy restore in room {room_id} failed: {error:?}");
            IdentityError::Protocol
        })?;
        if let Some(pending) = self.pending_physics.get_mut(&room_id) {
            pending.remove(&ticket);
        }
        let (mut own, others) = Self::split_arena_frames(room, frames, Some(ticket));
        for (ticket, frames) in others {
            self.deliver(ticket, frames)?;
        }
        for output in gravity {
            own.extend(self.deliver_gravity_output(room_id, Some(ticket), None, now, output)?);
        }
        if let Some(owner) = owner {
            for frame in self.remove_room_buffs_for_source(room_id, owner) {
                self.broadcast_room(room_id, frame.clone(), Some(ticket))?;
                own.push(frame);
            }
        }
        Ok(own.into_iter().map(encoded_response).collect())
    }

    /// Restore the loadout and absolute HP before the private-server revive frame.
    fn apply_arena_tick(
        &mut self,
        room_id: crate::arena::RoomId,
        local: Option<crate::arena::MemberId>,
        tick: crate::arena_infinite::ArenaTick,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let ended = tick.ended;
        let revive_now = unix_millis()? as f64 / 1000.0;
        let mut restored = Vec::new();
        let mut owner_states = Vec::new();
        let mut poses = Vec::new();
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if ended {
                room.accepting_entrants = false;
                room.aero_toggles.clear();
            }
            for revival in tick.revivals {
                let guid = revival.guid;
                let protection = room.bots.revive_protection();
                room.invalidate_life(guid);
                let ticket = room
                    .members
                    .iter()
                    .find(|(_, member)| member.player.id.get() as u64 == guid)
                    .map(|(ticket, _)| *ticket);
                if ticket.is_some_and(|ticket| room.members[&ticket].dismantled) {
                    continue;
                }
                let (plan, health, snapshot, human) = if let Some(ticket) = ticket {
                    room.forces.retain(|_, force| force.owner != ticket);
                    if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                        pending.remove(&ticket);
                    }
                    // A capture revival reuses the reserved seat (team and
                    // lane) of entry; the mode tick carries no spawn for
                    // 600/602/604, so an unset pose would revive where it fell.
                    let capture_spawn = if revival.spawn.is_none()
                        && matches!(room.match_type, 600 | 602 | 603 | 604)
                    {
                        self.mode_matches
                            .get(&room_id)
                            .and_then(|mode| Self::capture_seat_pose(mode, room, guid))
                    } else {
                        None
                    };
                    let capture_room = matches!(room.match_type, 600 | 602 | 603 | 604);
                    let member = room.members.get_mut(&ticket).unwrap();
                    if capture_room {
                        let body = match member.participation {
                            crate::arena::Participation::Observing(_) => {
                                Some(crate::arena_messages::observe_end())
                            }
                            crate::arena::Participation::Choosing => {
                                Some(crate::arena_messages::combat_blueprint_updated())
                            }
                            crate::arena::Participation::Combat => None,
                        };
                        if let Some(body) = body {
                            owner_states.push(crate::arena_infinite::ArenaFrame {
                                to: Some(guid),
                                body,
                            });
                        }
                        member.capture_selection_deadline = None;
                        member.capture_selection_preparing = false;
                    }
                    member.participation = crate::arena::Participation::Combat;
                    member.plan = member.respawn_plan.clone();
                    member.repair_plan = member.plan.clone();
                    member.health = self
                        .config
                        .combat
                        .initial_health(
                            crate::blueprints::garage_mode(member.plan.id),
                            &member.plan,
                        )
                        .map_err(|_| IdentityError::Protocol)?;
                    member.skills.clear();
                    member.barrels.clear();
                    member.shields.clear();
                    if let Some((pos, rotation)) = capture_spawn {
                        member.snapshot.pos = pos;
                        member.snapshot.rotation = rotation;
                        member.snapshot.grounded = 0;
                        member.snapshot.in_contact = 0;
                    } else if let Some(pos) = revival.spawn {
                        member.snapshot.pos = pos;
                    }
                    member.snapshot.velocity = [0.0; 3];
                    member.snapshot.angular_velocity = [0.0; 3];
                    (
                        member.plan.clone(),
                        member.health.clone(),
                        member.snapshot,
                        true,
                    )
                } else if room.bots.actor(guid).is_some() {
                    room.bots
                        .revive(guid, revival.spawn, &self.config.combat)
                        .map_err(|_| IdentityError::Protocol)?;
                    let actor = room.bots.actor(guid).unwrap();
                    (
                        actor.blueprint().clone(),
                        room.bots.health(guid).unwrap().clone(),
                        actor.snapshot(),
                        false,
                    )
                } else {
                    continue;
                };
                if human {
                    room.start_revive_protection(guid, protection);
                    // Official s4: the core revive publishes 324
                    // {guid=tank, type_id=1001, skin_type=0}; 325 follows after
                    // five seconds from the instrument tick.
                    restored.push(crate::arena_infinite::ArenaFrame {
                        to: None,
                        body: crate::combat_status::encode_buff_add(guid, 1001, 0),
                    });
                    room.revive_buffs.push(crate::arena::ReviveBuff {
                        guid,
                        del_at: revive_now + crate::arena::REVIVE_BUFF_SECONDS,
                    });
                }
                let mass = crate::arena_messages::plan_mass(&self.config.combat, &plan);
                restored.push(crate::arena_infinite::ArenaFrame {
                    to: None,
                    body: crate::arena_messages::update_tank_plan(
                        guid,
                        &plan,
                        mass,
                        crate::trial_messages::TankUpdateSource::Init3,
                        &self.config.combat,
                        crate::blueprints::garage_mode(plan.id),
                    )
                    .map_err(|_| IdentityError::Protocol)?,
                });
                for (key, block) in health {
                    restored.push(crate::arena_infinite::ArenaFrame {
                        to: None,
                        body: crate::arena_messages::combat_hp(guid, key, block.hp),
                    });
                    // A revived tank rebuilds every block at full HP; the HUD
                    // status has to follow or the native bar stays damaged.
                    restored.push(crate::arena_infinite::ArenaFrame {
                        to: None,
                        body: crate::arena_messages::combat_hp_status(
                            guid,
                            key,
                            crate::arena::combat::hp_status(block.hp, block.max_hp),
                        ),
                    });
                }
                poses.push(crate::arena_infinite::ArenaFrame {
                    to: None,
                    body: crate::arena_messages::physics_full(guid, &snapshot),
                });
                // A revive re-seeds the owner's pose; hand the hero straight
                // back to its native simulation so hover and driving resume.
                // The order copies scene entry (110, 111, 104): a dead or
                // spectating client may have been left with enable=0, so arm
                // local simulation again before releasing the native body.
                // `Some(guid)` only resolves to entered members, so a revived
                // bot never gets this hero-only pair.
                poses.push(crate::arena_infinite::ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_messages::toggle_simulate(snapshot.frame_cnt, true),
                });
                poses.push(crate::arena_infinite::ArenaFrame {
                    to: Some(guid),
                    body: crate::arena_messages::client_kinematic(snapshot.frame_cnt, 0),
                });
            }
        }
        if ended {
            restored.extend(self.end_smoke_11030(room_id).into_iter().map(|body| {
                crate::arena_infinite::ArenaFrame { to: None, body }
            }));
            restored.extend(self.end_nightingale_1011(room_id).into_iter().map(|body| {
                crate::arena_infinite::ArenaFrame { to: None, body }
            }));
        }
        restored.extend(tick.frames);
        restored.extend(owner_states);
        restored.extend(poses);
        let (own, deliveries) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            Self::split_arena_frames(room, restored, local)
        };
        for (ticket, frames) in deliveries {
            self.deliver(ticket, frames)?;
        }
        if ended && !self.activity_settled.contains(&room_id) {
            let finished = self.rooms.get(room_id).map(|room| {
                (
                    room.match_type,
                    room.members
                        .values()
                        .filter(|member| member.entered)
                        .map(|member| member.player.id)
                        .collect::<Vec<_>>(),
                )
            });
            if let Some((mode, players)) = finished {
                for player in players {
                    let frames =
                        self.client_activity_event(player, "match_complete", 1, Some(mode))?;
                    if frames.is_empty() {
                        continue;
                    }
                    let ticket = self
                        .game_sessions
                        .iter()
                        .find(|(_, session)| {
                            session
                                .as_ref()
                                .is_some_and(|session| session.player == player)
                        })
                        .map(|(ticket, _)| *ticket);
                    if let Some(ticket) = ticket {
                        self.deliver(ticket, frames)?;
                    }
                }
                self.activity_settled.insert(room_id);
            }
        }
        let mut output: Vec<ClearFrame> = own.into_iter().map(encoded_response).collect();
        output.extend(self.complete_capture_tank_selections(room_id, local)?);
        Ok(output)
    }

    /// Game3027 `s_cleanup_self` (dismantle self). The client has already
    /// confirmed the scene action; acknowledge it with the native Game1033
    /// scene body carrying the dismantled tank's mass properties. In combat
    /// scenes the same wire id is intercepted by the combat module instead.
    fn game_cleanup_self(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() || game.phase != Phase::GameConnected {
            return Err(IdentityError::Protocol);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let (tickets, mass) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered {
                return Err(IdentityError::WrongPhase);
            }
            let tickets = room
                .members
                .iter()
                .filter(|(_, member)| member.entered)
                .map(|(ticket, _)| *ticket)
                .collect::<Vec<_>>();
            let mass = crate::arena_messages::plan_mass(&self.config.combat, &member.plan);
            (tickets, mass)
        };
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            member.dismantled = true;
            member.skills.clear();
            member.barrels.clear();
            member.shields.clear();
            room.forces.retain(|_, force| force.owner != game.ticket);
            room.invalidate_life(game.player.get() as u64);
        }
        if let Some(pending) = self.pending_physics.get_mut(&room_id) {
            pending.remove(&game.ticket);
        }
        let body = crate::arena_messages::cleanup_self(
            game.player.get() as u64,
            mass,
            crate::arena_messages::ARENA_TANK_MASS_CENTER,
            [
                crate::arena_messages::ARENA_TANK_INERTIA[0] * mass,
                crate::arena_messages::ARENA_TANK_INERTIA[1] * mass,
                crate::arena_messages::ARENA_TANK_INERTIA[2] * mass,
            ],
        );
        let output = vec![encoded_response(body.clone())];
        for ticket in tickets {
            if ticket != game.ticket {
                self.deliver(ticket, vec![body.clone()])?;
            }
        }
        Ok(output)
    }

    /// An explicit rebuild path ends Game3027's dismantled state for this
    /// member: re-entering the scene, opening or applying the editor, or
    /// switching the blueprint.
    fn restore_member_tank(&mut self, game: &GameSession) {
        let Some(room_id) = game.arena else {
            return;
        };
        if let Some(member) = self
            .rooms
            .get_mut(room_id)
            .and_then(|room| room.members.get_mut(&game.ticket))
        {
            member.dismantled = false;
        }
    }

    /// Apply an edited body without teleporting the tank. A refit is a posture
    /// correction: the scene pose, momentum and frame counter stay exactly as
    /// the native client reported them, while block identity, health and the
    /// skill runtime follow the new plan. Only blocks that disappeared from
    /// the plan lose their cooldown and their force windows.
    fn refit_member_plan(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        plan: crate::trial_messages::BlueprintData,
        source: crate::trial_messages::TankUpdateSource,
    ) -> Result<(Vec<Vec<u8>>, Vec<crate::arena::MemberId>), IdentityError> {
        let fresh = self
            .config
            .combat
            .initial_health(crate::blueprints::garage_mode(plan.id), &plan)
            .map_err(|_| IdentityError::Protocol)?;
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let mut plan = plan;
        if room.match_type() == 400 && room.map_scene_id() == 203 {
            let layout = crate::trial_messages::StaticBlueprintData::from_blueprint(&plan);
            plan.skill_plan = self.config.combat.with_default_skill_plan(&layout).skill_plan;
        }
        let member = room
            .members
            .get_mut(&ticket)
            .ok_or(IdentityError::WrongPhase)?;
        let guid = member.player.id.get() as u64;
        room.aero_toggles.remove_owner(guid);
        let carried = std::mem::take(&mut member.health);
        let mut health = BTreeMap::new();
        for (key, mut block) in fresh {
            if let Some(old) = carried.get(&key)
                && old.block_type == block.block_type
            {
                // Armour already lost survives the refit instead of healing.
                block.hp = old.hp.min(block.max_hp);
            }
            health.insert(key, block);
        }
        member.plan = plan;
        member.beacon.clear();
        if let Some(pending) = self.pending_physics.get_mut(&room_id) {
            pending.remove(&ticket);
        }
        member.repair_plan = member.plan.clone();
        member.respawn_plan = member.plan.clone();
        member.health = health;
        let live: BTreeSet<u64> = member.plan.plan.iter().map(|block| block.id).collect();
        member.skills.retain(|guid, _| live.contains(guid));
        member.barrels.retain(|guid, _| live.contains(guid));
        room.forces
            .retain(|_, force| force.owner != ticket || live.contains(&force.block_guid));
        let mass = crate::arena_messages::plan_mass(&self.config.combat, &member.plan);
        let mut frames = vec![
            crate::arena_messages::update_tank(member, mass, source, &self.config.combat)
                .map_err(|_| IdentityError::Protocol)?,
        ];
        for (key, block) in &member.health {
            frames.push(crate::arena_messages::combat_hp(guid, *key, block.hp));
            frames.push(crate::arena_messages::combat_hp_status(
                guid,
                *key,
                crate::arena::combat::hp_status(block.hp, block.max_hp),
            ));
        }
        // Posture correction only: republish the pose the client already owns
        // so observers converge without a teleport to the spawn point.
        frames.push(crate::arena_messages::physics(guid, &member.snapshot));
        let recipients = room
            .members
            .iter()
            .filter(|(other, member)| **other != ticket && member.entered)
            .map(|(other, _)| *other)
            .collect();
        Ok((frames, recipients))
    }

    /// Game4002 (empty body) from the scene settings unstuck control.
    fn game_unstuck_request(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let guid = game.player.get() as u64;
        let capture_pose = self.capture_owner_pose(room_id, guid);
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let alive = room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(guid))
            .is_none_or(|entry| entry.alive);
        let capture = matches!(room.match_type, 600 | 602 | 603 | 604);
        let spawn = room.world.initial_snapshot();
        let Some(member) = room.members.get_mut(&game.ticket) else {
            return Ok(Vec::new());
        };
        if !member.entered
            || member.dismantled
            || member.participation != crate::arena::Participation::Combat
            || !alive
        {
            return Ok(Vec::new());
        }
        let destination = if capture {
            capture_pose
        } else {
            Some((spawn.pos, spawn.rotation))
        };
        let Some((position, rotation)) = destination else {
            return Ok(Vec::new());
        };
        let frame_cnt = member.snapshot.frame_cnt;
        let mut snapshot = spawn;
        snapshot.frame_cnt = frame_cnt;
        snapshot.pos = position;
        snapshot.rotation = rotation;
        snapshot.velocity = [0.0; 3];
        snapshot.angular_velocity = [0.0; 3];
        snapshot.grounded = 0;
        snapshot.in_contact = 0;
        member.snapshot = snapshot;
        member.beacon.clear();
        if let Some(pending) = self.pending_physics.get_mut(&room_id) {
            pending.remove(&game.ticket);
        }
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        let pose = crate::arena_messages::physics_full(guid, &snapshot);
        for ticket in recipients {
            self.deliver(ticket, vec![pose.clone()])?;
        }
        Ok(Self::owner_return_frames(guid, &snapshot, pose))
    }

    fn owner_return_frames(
        guid: u64,
        snapshot: &crate::client_gameplay::ClientSnapshot,
        pose: Vec<u8>,
    ) -> Vec<ClearFrame> {
        vec![
            encoded_response(pose),
            encoded_response(crate::arena_messages::update_pos(
                guid,
                snapshot.pos,
                snapshot.rotation,
            )),
            encoded_response(crate::arena_messages::client_kinematic(
                snapshot.frame_cnt,
                0,
            )),
        ]
    }

    /// Whether one `info_combat_actions` row is a presentation action that the
    /// official server relays as Game1038. The recovered catalog is the source:
    /// `client_perform=1` marks a row the client performs locally, an explicit
    /// `only_sync_self` keeps it on the actor, and the three server-only
    /// templates (`damage`, `persist`, `check_weapon_blocked`) must never leave
    /// the server.
    fn relays_combat_action(
        actions: &std::collections::BTreeMap<String, serde_json::Value>,
        name: &str,
    ) -> bool {
        let Some(row) = actions.get(name) else {
            return false;
        };
        if row
            .get("client_perform")
            .and_then(serde_json::Value::as_u64)
            != Some(1)
        {
            return false;
        }
        if row
            .get("only_sync_self")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            != 0
        {
            return false;
        }
        !matches!(
            row.get("template").and_then(serde_json::Value::as_str),
            Some("damage" | "persist" | "check_weapon_blocked")
        )
    }

    fn game_combat_actions(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::{CombatRequest, EquipmentControl};
        let CombatRequest::Actions(actions) = crate::arena::combat::decode_request(1033, payload)
            .map_err(|_| IdentityError::Protocol)?
        else {
            return Err(IdentityError::Protocol);
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        if self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .is_some_and(|member| member.dismantled)
        {
            return Ok(Vec::new());
        }
        if game.phase == Phase::GameLoading {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered {
                return Ok(Vec::new());
            }
        }
        let witness = game.player.get() as u64;
        let mode_ended = self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended);
        let mut output = Vec::new();
        let mut placed_frames = Vec::new();
        let mut forwarded = Vec::new();
        for action in actions {
            let hit = {
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                if !room
                    .members
                    .get(&game.ticket)
                    .is_some_and(|member| member.entered)
                {
                    return Err(IdentityError::WrongPhase);
                }
                // Only a finished round stops damage. A scene without the
                // recovered 700-family rule set still settles hits, so a hit in
                // another arena mode is not silently dropped.
                if room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                    || mode_ended
                {
                    continue;
                }
                let human = room
                    .members
                    .values()
                    .find(|member| member.player.id.get() as u64 == action.attacker);
                let shooter = if let Some(member) = human {
                    if action.attacker != witness
                        || member.participation != crate::arena::Participation::Combat
                    {
                        continue;
                    }
                    Some((&member.plan, EquipmentControl::Player))
                } else {
                    room.bots
                        .actor(action.attacker)
                        .filter(|actor| actor.is_alive())
                        .map(|actor| (actor.blueprint(), EquipmentControl::AutonomousRobot))
                };
                let Some((plan, control)) = shooter else {
                    continue;
                };
                let Some(block) = plan.plan.iter().find(|block| block.id == action.block_guid)
                else {
                    continue;
                };
                if matches!(control, EquipmentControl::Player)
                    && identity_stage_gatling::owns(game, block.block_type)
                {
                    continue;
                }
                let Some(weapon) = self.config.combat.weapon(
                    crate::blueprints::garage_mode(plan.id),
                    block,
                    control,
                ) else {
                    continue;
                };
                if matches!(control, EquipmentControl::Player)
                    && crate::arena::combat::charge_ray_runtime::manages(
                        block.block_type,
                        weapon.weapon_type_id,
                    )
                    && std::str::from_utf8(&action.action_type)
                        .is_ok_and(crate::arena::combat::charge_ray_runtime::manages_action)
                {
                    continue;
                }
                if matches!(control, EquipmentControl::Player)
                    && identity_piercing_ray_3104010::manages(block.block_type, weapon.weapon_type_id)
                    && identity_piercing_ray_3104010::manages_action(&action.action_type)
                {
                    continue;
                }
                if matches!(control, EquipmentControl::Player)
                    && identity_smoke_11030::owns_report(
                        block.block_type, weapon.weapon_type_id, &action.action_type,
                    )
                {
                    continue;
                }
                if matches!(control, EquipmentControl::Player)
                    && crate::arena::combat::bomb_plane::manages(
                        block.block_type,
                        weapon.weapon_type_id,
                    )
                    && (matches!(action.action_type.as_slice(), b"raycast_emit_1204070" | b"raycast_emit_2013030")
                        || action.action_type.starts_with(b"damage_"))
                {
                    // The active plane creates each observed bolt and its
                    // eventual hit once, on the room's flight path.
                    continue;
                }
                if (crate::arena::combat::skill_emitter::manages(weapon.weapon_type_id)
                    || crate::arena::combat::emp_trap::venture::manages(block.block_type, weapon.weapon_type_id))
                    && (action.action_type.starts_with(b"emit_")
                        || action.action_type.starts_with(b"damage_")
                        || action.action_type.starts_with(b"overlap_")
                        || (crate::arena::combat::shock::manages(weapon.weapon_type_id)
                            && crate::arena::combat::shock::impact_action(&action.action_type)))
                {
                    continue;
                }
                if crate::arena::combat::balloon_bomb::owns_report(
                    block.block_type,
                    weapon.weapon_type_id,
                    &action.action_type,
                ) {
                    continue;
                }
                // Launches and direct hit reports from a silenced module are
                // inactive. Damage tied to an already launched emitter stays
                // on the existing projectile settlement path.
                if matches!(control, EquipmentControl::Player)
                    && (action.action_type.starts_with(b"emit_")
                        || action.action_type.starts_with(b"raycast_emit_")
                        || action.action_type == b"enable_laser"
                        || (action.emit_guid == 0 && action.action_type.starts_with(b"damage_")))
                    && room.emp_silence.is_silenced(
                        action.attacker,
                        action.block_guid,
                        Instant::now(),
                    )
                {
                    continue;
                }
                let rules_running = room.infinite.as_ref().is_some_and(|rules| {
                    rules.phase() == crate::arena_infinite::ArenaPhase::Running
                });
                // The official s4 window relays exactly the presentation rows:
                // all 36 act_types are `client_perform=1` templates (emit,
                // raycast_emit, sfx, sound, show_mortar_alarm, enable_laser,
                // disable_laser) and `persist`/`damage`/`check_weapon_blocked`
                // never appear. The `info_combat_actions` row is therefore the
                // relay test, not the act_type prefix. HP only moves through the
                // `damage_*` path below, so a relayed row cannot settle damage
                // twice.
                if matches!(control, EquipmentControl::Player)
                    && let Ok(name) = std::str::from_utf8(&action.action_type)
                    && Self::relays_combat_action(&self.config.combat.actions, name)
                {
                    // These two auto guns use different player and robot rays.
                    // Only the equipped player's start action may be relayed.
                    if matches!(block.block_type, 4021 | 4022)
                        && is_auto_gun_skill(&weapon.config)
                        && name.starts_with("raycast_emit_")
                        && !weapon.config.start_action.as_array().is_some_and(|actions| {
                            actions.iter().any(|action| action.as_str() == Some(name))
                        })
                    {
                        continue;
                    }
                    // These presentation actions already come from the room's
                    // authoritative emitter and must only play once.
                    if (crate::arena::combat::player_authoritative_projectile(block.block_type)
                        && matches!(name, "sfx_410003" | "sound_410001"))
                        || (crate::arena::volley::tracker::is_tracker_block(block.block_type)
                            && matches!(name, "sfx_412004" | "sfx_412003" | "sound_412001" | "sfx_412005"))
                    {
                        continue;
                    }
                    if name == "emit_3704020"
                        && identity_airdefence::manages(block.block_type, weapon.weapon_type_id)
                    {
                        identity_magnet::refresh_fixed_combat_teams(room, self.mode_matches.get(&room_id));
                        identity_airdefence::accept_room_report(
                            room, &self.config.combat, game.ticket, &action, &self.arena_geometry,
                            self.skill_placements.get(&room_id), Instant::now(),
                        );
                    }
                    if room.match_type() == 1201
                        && (name.starts_with("raycast_emit_") || name.starts_with("emit_") || name == "enable_laser")
                        && weapon.config.start_action.as_array().is_some_and(|actions| {
                            actions.iter().any(|value| value.as_str() == Some(name))
                        })
                    {
                        // One catalog-linked, authenticated firing record was
                        // admitted. This is not a claim of a landed hit.
                        room.pk_1201_combat_started = true;
                    }
                    forwarded.push(action.clone());
                    continue;
                }
                if action.attacker == action.target || action.target == 0 {
                    continue;
                }
                if !room
                    .infinite
                    .as_ref()
                    .and_then(|rules| rules.competitor(action.attacker))
                    .is_none_or(|entry| entry.alive)
                    || !room
                        .infinite
                        .as_ref()
                        .and_then(|rules| rules.competitor(action.target))
                        .is_none_or(|entry| entry.alive)
                {
                    continue;
                }
                // Every weapon reports its own `damage_<weapon id>` action.
                // Accept any damage action carried by a block the attacker
                // really owns instead of the old 4020-only whitelist.
                if !action.action_type.starts_with(b"damage_") {
                    continue;
                }
                if identity_airdefence::manages(block.block_type, weapon.weapon_type_id) {
                    continue;
                }
                if matches!(control, EquipmentControl::Player)
                    && crate::arena::combat::firegun::manages(
                        block.block_type,
                        weapon.weapon_type_id,
                    )
                {
                    // The room owns firegun hit selection. Native presentation
                    // records above may still be relayed without settling HP.
                    continue;
                }
                let Ok(action_name) = std::str::from_utf8(&action.action_type) else {
                    continue;
                };
                if !self
                    .config
                    .combat
                    .weapon_owns_damage_action(&weapon.config, action_name)
                {
                    continue;
                }
                if room.has_spec_perm(
                    action.attacker,
                    crate::combat_status::COMBAT_SPEC_INVISIBLE,
                ) {
                    continue;
                }
                let Some(damage) = crate::arena::combat::reported_shot_damage(
                    block.block_type,
                    weapon.config.damage,
                ) else {
                    continue;
                };
                // A deployed object consumes the recovered building column.
                // Charging the module value when that column is absent would
                // invent a number the original profile does not contain.
                let building_damage = self
                    .config
                    .combat
                    .weapon_damage(weapon.weapon_type_id)
                    .and_then(|damage| damage.damage_vs_building);
                let bot_serial = if matches!(control, EquipmentControl::AutonomousRobot) {
                    let Some(serial) = crate::arena::volley::serial_from_extra(&action.extra_args)
                    else {
                        continue;
                    };
                    if !room.volleys.accepts(
                        serial,
                        action.attacker,
                        action.block_guid,
                        action.target,
                    ) {
                        continue;
                    }
                    Some(serial)
                } else {
                    None
                };
                let target_ticket = room
                    .members
                    .iter()
                    .find(|(_, member)| member.player.id.get() as u64 == action.target)
                    .map(|(ticket, _)| *ticket);
                let Some(block_hash) = crate::arena::combat::target_block_hash(&action.extra_args)
                    .map_err(|_| IdentityError::Protocol)?
                else {
                    continue;
                };
                // Ice-wall segments and deployed turrets are server-owned
                // entities with their own GUID, so the native damage action
                // can target them directly. Settle and retire them here before
                // the player/robot lookup would drop the report.
                if target_ticket.is_none() && room.bots.actor(action.target).is_none() {
                    let is_placed = self
                        .skill_placements
                        .get(&room_id)
                        .is_some_and(|placed| placed.get(action.target).is_some());
                    if is_placed {
                        if let Some(placed_hit) = building_damage.and_then(|building_damage| {
                            self.skill_placements
                                .get_mut(&room_id)
                                .and_then(|placed| placed.hit(action.target, building_damage))
                        }) {
                            if let Some(serial) = bot_serial {
                                room.volleys.consume(serial, action.block_guid);
                            }
                            if placed_hit.after_hp <= 0.0 {
                                placed_frames.push(placed_hit.item.destroy_frame());
                            } else if let Some(frame) = placed_state_frame(&placed_hit) {
                                placed_frames.push(frame);
                            }
                        }
                        continue;
                    }
                }
                if matches!(control, EquipmentControl::Player)
                    && crate::arena::combat::room_settles_player_projectile_damage(block.block_type)
                {
                    continue;
                }
                let attacker_pos = room
                    .members
                    .values()
                    .find(|member| member.player.id.get() as u64 == action.attacker)
                    .map(|member| member.snapshot.pos)
                    .or_else(|| {
                        room.bots
                            .actor(action.attacker)
                            .map(|actor| actor.snapshot().pos)
                    })
                    .unwrap_or([0.0; 3]);
                // A Game1033 `damage_*` row is a client report, so the native
                // target must still be the first visible tank block. Shield
                // pools are especially sensitive here: without this gate a
                // forged report could drain a 7020 barrier from any distance
                // or through scene geometry.
                let reported_block_type = target_ticket
                    .and_then(|ticket| {
                        room.members
                            .get(&ticket)
                            .and_then(|member| member.health.get(&block_hash))
                            .map(|block| block.block_type)
                    })
                    .or_else(|| {
                        room.bots
                            .health(action.target)
                            .and_then(|health| health.get(&block_hash))
                            .map(|block| block.block_type)
                    });
                if reported_block_type
                    .is_some_and(crate::arena::combat::is_shield_block)
                {
                    let Some(target_center) = room.target_block_center(action.target, block_hash)
                    else {
                        continue;
                    };
                    let origin = room
                        .members
                        .values()
                        .find(|member| member.player.id.get() as u64 == action.attacker)
                        .and_then(|member| {
                            member
                                .barrels
                                .get(&action.block_guid)
                                .and_then(|barrel| {
                                    let selected =
                                        usize::try_from(barrel.selected).unwrap_or(usize::MAX);
                                    barrel
                                        .positions
                                        .get(selected)
                                        .or_else(|| barrel.positions.first())
                                })
                        })
                        .copied()
                        .or_else(|| {
                            room.bots
                                .actor(action.attacker)
                                .map(|actor| actor.snapshot().pos)
                        })
                        .unwrap_or(attacker_pos);
                    let range = weapon
                        .config
                        .max_distance
                        .filter(|value| value.is_finite() && *value > 0.0);
                    if !shield_hit_preflight(
                        room,
                        origin,
                        action.target,
                        block_hash,
                        range,
                    ) {
                        continue;
                    }
                    let first = crate::arena::combat::hitscan::first_block_along(
                        room,
                        action.attacker,
                        origin,
                        target_center,
                        range.unwrap_or(f32::INFINITY),
                    );
                    if first.is_none_or(|first| {
                        first.target != action.target || first.block_hash != block_hash
                    }) {
                        continue;
                    }
                } else if matches!(control, EquipmentControl::Player) {
                    // Only the recovered straight-ray rows get this gate;
                    // projectile, overlap/cone/area and persistent actions
                    // keep their existing settlement semantics. Robot damage
                    // is already bound to a server-issued volley serial by its
                    // own AI, so a witness report is not re-judged as a client
                    // ray from the robot's hull centre.
                    let origin = crate::arena::combat::reported_hit_origin(
                        room,
                        action.attacker,
                        action.block_guid,
                        attacker_pos,
                    );
                    if !crate::arena::combat::reported_damage_hit_allowed(
                        room,
                        action.attacker,
                        origin,
                        action.target,
                        block_hash,
                        block.block_type,
                        weapon.weapon_type_id,
                        &action.action_type,
                        &self.config.combat,
                    ) {
                        continue;
                    }
                }
                let shield_window = reported_block_type
                    .is_some_and(crate::arena::combat::is_shield_block)
                    .then(|| {
                        reported_shot_interval(
                            &weapon.config,
                            &self.config.combat,
                            crate::blueprints::garage_mode(plan.id),
                        )
                    })
                    .flatten()
                    .map(|interval| {
                        (
                            (room_id, action.attacker, block.block_type),
                            interval,
                        )
                    });
                // Game1033 and Game3049 can both report client-performed
                // auto-gun hits. Share the existing private compatibility
                // window for these two physical variants.
                let auto_window = (matches!(control, EquipmentControl::Player)
                    && matches!(block.block_type, 4021 | 4022)
                    && is_auto_gun_skill(&weapon.config))
                    .then(|| {
                        (
                            (room_id, action.attacker, block.block_type),
                            auto_gun_interval(
                                &weapon.config,
                                &self.config.combat,
                                crate::blueprints::garage_mode(plan.id),
                            ),
                        )
                    });
                let now = Instant::now();
                if let Some((window_key, interval)) = auto_window
                    && self
                        .auto_gun_last_hit
                        .get(&window_key)
                        .is_some_and(|last| now.duration_since(*last).as_secs_f32() < interval)
                {
                    continue;
                }
                if let Some((window_key, interval)) = shield_window
                    && self
                        .shield_hit_last
                        .get(&window_key)
                        .is_some_and(|last| {
                            now.duration_since(*last).as_secs_f32() < interval
                        })
                {
                    continue;
                }
                let outcome = match target_ticket {
                    Some(ticket) => room.resolve_member_hit(
                        ticket,
                        block_hash,
                        damage,
                        &action.action_type,
                        action.attacker,
                        attacker_pos,
                        // Without a running 700-family rule set there is no
                        // death/revive flow, so a zeroed core is announced as a
                        // destroyed block instead of stalling at 0 HP.
                        !rules_running,
                        &self.config.combat,
                    ),
                    None => room.resolve_bot_reported_hit(
                        action.attacker,
                        action.target,
                        block_hash,
                        damage,
                        &action.action_type,
                        !rules_running,
                        &self.config.combat,
                    ),
                };
                let Some(outcome) = outcome else {
                    continue;
                };
                if let Some(serial) = bot_serial {
                    room.volleys.consume(serial, action.block_guid);
                }
                if let Some((window_key, _)) = shield_window {
                    self.shield_hit_last.insert(window_key, now);
                }
                if let Some((window_key, _)) = auto_window {
                    self.auto_gun_last_hit.insert(window_key, now);
                }
                (
                    outcome,
                    crate::arena_infinite::DamageSource::shot_by(
                        action.attacker,
                        weapon.weapon_type_id,
                    ),
                    unix_millis()? as f64 / 1000.0,
                )
            };
            let applied = self.room_hit_tick(room_id, hit.0, hit.1, hit.2)?;
            output.extend(self.apply_arena_tick(room_id, Some(game.ticket), applied)?);
        }
        if !placed_frames.is_empty() {
            let recipients: Vec<_> = self
                .rooms
                .get(room_id)
                .map(|room| {
                    room.members
                        .iter()
                        .filter(|(ticket, member)| {
                            member.entered
                                && **ticket != game.ticket
                                && self
                                    .game_sessions
                                    .get(*ticket)
                                    .is_some_and(Option::is_some)
                        })
                        .map(|(ticket, _)| *ticket)
                        .collect()
                })
                .unwrap_or_default();
            for ticket in recipients {
                self.deliver(ticket, placed_frames.clone())?;
            }
            // The active request's session is temporarily taken out of
            // `game_sessions`; its frames travel through the response instead.
            output.extend(placed_frames.iter().cloned().map(encoded_response));
        }
        if !forwarded.is_empty() {
            let recipients: Vec<_> = self
                .rooms
                .get(room_id)
                .map(|room| {
                    room.members
                        .iter()
                        .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                        .map(|(ticket, _)| *ticket)
                        .collect()
                })
                .unwrap_or_default();
            let bodies = forwarded
                .iter()
                .map(crate::arena_messages::combat_action)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| IdentityError::Protocol)?;
            for ticket in recipients {
                self.deliver(ticket, bodies.clone())?;
            }
        }
        Ok(output)
    }

    /// Game3020 `s_bullet_hit_target`: the firing client reports the block its
    /// projectile hit (`weapon_block_type`, `tank_guid`, `block_hash`,
    /// `bullet_guid`). The original server owns absolute HP, so this settles the
    /// projectile path with the same bodies as the native raycast path: Game301
    /// for every observer (the shooter included), Game1021 plus Game1022 carry
    /// the tank's new mass when the block breaks, and Game1030 goes to the
    /// victim alone.
    fn game_bullet_hit(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let hit = crate::arena::combat::decode_bullet_hit(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let attacker = game.player.get() as u64;
        if hit.tank_guid == 0 || hit.tank_guid == attacker || hit.bullet_guid == 0
            || crate::arena::combat::missile_action::is_player_guided(hit.weapon_block_type)
            || hit.weapon_block_type == crate::arena::combat::charge_ray_runtime::WEAPON_TYPE
            || hit.weapon_block_type == identity_piercing_ray_3104010::WEAPON_TYPE
            || identity_stage_gatling::owns(game, hit.weapon_block_type)
        {
            return Ok(Vec::new());
        }
        if crate::arena::combat::room_settles_player_projectile_damage(hit.weapon_block_type) {
            return Ok(Vec::new());
        }
        // The 10 s capture preparation is a no-damage window; dropping the
        // report before settlement also keeps every block at full HP.
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture)
        {
            return Ok(Vec::new());
        }
        let mode_active = self.mode_matches.contains_key(&room_id);
        let mode_ended = self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended);
        let mut placed_frames = None;
        let mut placed_target: Option<(u64, u16)> = None;
        let mut hand_gun_rejection: Option<(&'static str, String)> = None;
        let mut hand_gun_note: Option<(&'static str, String)> = None;
        let mut hand_gun_window: Option<((crate::arena::RoomId, u64, u32), f32)> = None;
        let mut generic_rejection: Option<(&'static str, String)> = None;
        let mut generic_window: Option<((crate::arena::RoomId, u64, u32), f32)> = None;
        let prepared = 'prepare: {
            let room = self
                .rooms
                .get(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                || mode_ended
            {
                return Ok(Vec::new());
            }
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered || member.participation != crate::arena::Participation::Combat {
                return Ok(Vec::new());
            }
            if room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_INVISIBLE) {
                return Ok(Vec::new());
            }
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let equipped = member
                .plan
                .plan
                .iter()
                .find(|block| block.block_type == hit.weapon_block_type);
            let equipped_weapon = equipped.and_then(|block| {
                self.config
                    .combat
                    .weapon(garage, block, EquipmentControl::Player)
            });
            if equipped_weapon.as_ref().is_some_and(|weapon| {
                crate::arena::combat::skill_emitter::manages(weapon.weapon_type_id)
                    || crate::arena::combat::emp_trap::venture::manages(hit.weapon_block_type, weapon.weapon_type_id)
                    || identity_airdefence::manages(hit.weapon_block_type, weapon.weapon_type_id)
                    || crate::arena::combat::balloon_bomb::manages(
                        hit.weapon_block_type,
                        weapon.weapon_type_id,
                    )
            }) {
                // These skill endpoints are room-owned. None of the recovered
                // emitter branches delegates an HP hit to the client.
                return Ok(Vec::new());
            }
            // The physical block first selects its native skill; the action
            // and profile then follow that skill id. A shared AI weapon id
            // must not inherit damage from a different physical tier.
            let action_type = equipped_weapon
                .as_ref()
                .and_then(|weapon| self.config.combat.damage_action_id(weapon.weapon_type_id))
                .or_else(|| self.config.combat.damage_action_id(hit.weapon_block_type))
                .unwrap_or("damage_4020")
                .as_bytes()
                .to_vec();
            let mut damage = equipped_weapon
                .as_ref()
                .and_then(|weapon| weapon.config.damage);
            let target_ticket = room
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == hit.tank_guid)
                .map(|(ticket, _)| *ticket);
            let checked_at = Instant::now();
            let mode = self.mode_matches.get(&room_id);
            let remote_target = self.remote_bombs.target_block(
                room_id, room, mode, hit.tank_guid, hit.block_hash, checked_at,
            );
            let controlled = self.remote_bombs.collision_proxies(room_id, room, mode, checked_at);
            let scene = room.geometry.as_deref().or_else(|| {
                remote_target.as_ref().map(|_| self.arena_geometry.as_ref())
            });
            let target_center = if let Some(ticket) = target_ticket {
                let Some(target) = room.members.get(&ticket) else {
                    return Ok(Vec::new());
                };
                if !target.entered
                    || target.participation != crate::arena::Participation::Combat
                    || !target.health.contains_key(&hit.block_hash)
                {
                    return Ok(Vec::new());
                }
                Some(crate::arena::volley::block_world_position(
                    target.snapshot,
                    hit.block_hash,
                ))
            } else if let Some(target) = room.bots.actor(hit.tank_guid) {
                if room
                    .bots
                    .health(hit.tank_guid)
                    .is_none_or(|health| !health.contains_key(&hit.block_hash))
                {
                    return Ok(Vec::new());
                }
                Some(crate::arena::volley::block_world_position(
                    target.snapshot(),
                    hit.block_hash,
                ))
            } else {
                remote_target.map(|target| target.center)
            };
            let mut attacker_pos = member.snapshot.pos;
            // 碧蓝使者 hand guns report Game3020, so the server has to verify
            // the equipped block, the recovered 250 range, the scene path and
            // the fire cadence before settling the 200/220 player-measured hit.
            // The reported block type is classified through the catalog even
            // when the attacker does not carry it, so a forged hand-gun report
            // cannot fall back to the generic 40-damage projectile path.
            if is_hand_gun_report(&self.config.combat, garage, hit.weapon_block_type) {
                let Some(block) = equipped else {
                    hand_gun_rejection = Some((
                        "attacker has no equipped block of the reported type",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                    break 'prepare None;
                };
                let Some(weapon) =
                    self.config.combat.weapon(garage, block, EquipmentControl::Player)
                else {
                    hand_gun_rejection = Some((
                        "reported block has no recovered hand-gun row",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                    break 'prepare None;
                };
                if !is_hand_gun_skill(&weapon.config) {
                    hand_gun_rejection = Some((
                        "reported block is not a hand gun",
                        format!(
                            "block {} resolves to component {:?}",
                            hit.weapon_block_type, weapon.config.weapon_component
                        ),
                    ));
                    break 'prepare None;
                }
                hand_gun_window = Some((
                    (room_id, attacker, hit.weapon_block_type),
                    hand_gun_interval(&weapon.config),
                ));
                if let Some(target_center) = target_center {
                    let range = weapon
                        .config
                        .max_distance
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .unwrap_or(HAND_GUN_MAX_DISTANCE);
                    let origin = member
                        .barrels
                        .get(&block.id)
                        .and_then(|barrel| barrel.positions.first().copied())
                        .unwrap_or(member.snapshot.pos);
                    let delta = [
                        target_center[0] - origin[0],
                        target_center[1] - origin[1],
                        target_center[2] - origin[2],
                    ];
                    let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
                    if !distance.is_finite() || distance <= 1e-4 {
                        hand_gun_rejection = Some((
                            "hand-gun target position is degenerate",
                            format!("distance {distance}"),
                        ));
                        break 'prepare None;
                    }
                    if distance > range {
                        hand_gun_rejection = Some((
                            "hand-gun target is outside recovered range",
                            format!("distance {distance:.2} > max_distance {range:.2}"),
                        ));
                        break 'prepare None;
                    }
                    if let Some(geometry) = scene {
                        match geometry.raycast(origin, delta, distance) {
                            crate::arena_geometry::RaySample::Hit {
                                distance: wall_distance,
                                ..
                            } if wall_distance + 0.05 < distance => {
                                hand_gun_rejection = Some((
                                    "scene geometry blocks the hand-gun ray",
                                    format!("wall {wall_distance:.2} < target {distance:.2}"),
                                ));
                                break 'prepare None;
                            }
                            crate::arena_geometry::RaySample::OutsideDomain if remote_target.is_some() => {
                                break 'prepare None;
                            }
                            crate::arena_geometry::RaySample::OutsideDomain => {
                                hand_gun_note = Some((
                                    "scene geometry outside domain; occlusion check skipped",
                                    format!("origin {origin:?} target {target_center:?}"),
                                ));
                            }
                            crate::arena_geometry::RaySample::Hit { .. }
                            | crate::arena_geometry::RaySample::Clear => {}
                        }
                    } else {
                        hand_gun_note = Some((
                            "room has no scene geometry; occlusion check skipped",
                            format!("room {room_id}"),
                        ));
                    }
                    let first = crate::arena::combat::hitscan::first_block_along_with_controlled_vehicles(
                        room,
                        attacker,
                        origin,
                        target_center,
                        range,
                        &controlled,
                    );
                    if first.is_none_or(|first| {
                        first.target != hit.tank_guid || first.block_hash != hit.block_hash
                    }) {
                        hand_gun_rejection = Some((
                            "hand-gun report does not name the first tank block",
                            format!(
                                "reported {}:{}, first {first:?}",
                                hit.tank_guid, hit.block_hash
                            ),
                        ));
                        break 'prepare None;
                    }
                    let Some(measured) = weapon
                        .config
                        .damage
                        .or_else(|| hand_gun_damage(hit.weapon_block_type))
                    else {
                        hand_gun_rejection = Some((
                            "hand-gun block has no recovered HP profile",
                            format!("reported block type {}", hit.weapon_block_type),
                        ));
                        break 'prepare None;
                    };
                    damage = Some(measured);
                    attacker_pos = origin;
                }
            } else if let Some(target_center) = target_center {
                let Some(block) = equipped else {
                    generic_rejection = Some((
                        "attacker has no equipped block of the reported type",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                    break 'prepare None;
                };
                let Some(weapon) =
                    self.config.combat.weapon(garage, block, EquipmentControl::Player)
                else {
                    generic_rejection = Some((
                        "reported block has no recovered weapon row",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                    break 'prepare None;
                };
                let Some(recovered_damage) = crate::arena::combat::reported_shot_damage(
                    hit.weapon_block_type,
                    weapon.config.damage,
                ) else {
                    generic_rejection = Some((
                        "reported projectile has no resolvable damage",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                    break 'prepare None;
                };
                damage = Some(recovered_damage);
                let origin = member
                    .barrels
                    .get(&block.id)
                    .and_then(|barrel| barrel.positions.first().copied())
                    .unwrap_or(member.snapshot.pos);
                let delta: [f32; 3] =
                    std::array::from_fn(|axis| target_center[axis] - origin[axis]);
                let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
                if !distance.is_finite() || distance <= 1e-4 {
                    generic_rejection = Some((
                        "projectile target position is degenerate",
                        format!("distance {distance}"),
                    ));
                    break 'prepare None;
                }
                let range = weapon
                    .config
                    .max_distance
                    .filter(|value| value.is_finite() && *value > 0.0);
                if let Some(range) = range
                    && distance > range
                {
                    generic_rejection = Some((
                        "projectile target is outside recovered range",
                        format!("distance {distance:.2} > max_distance {range:.2}"),
                    ));
                    break 'prepare None;
                }
                if let Some(geometry) = scene {
                    let direction = delta.map(|value| value / distance);
                    match geometry.raycast(origin, direction, distance) {
                        crate::arena_geometry::RaySample::Hit {
                            distance: wall_distance,
                            ..
                        } if wall_distance + 0.05 < distance => {
                            generic_rejection = Some((
                                "scene geometry blocks the projectile ray",
                                format!("wall {wall_distance:.2} < target {distance:.2}"),
                            ));
                            break 'prepare None;
                        }
                        crate::arena_geometry::RaySample::OutsideDomain if remote_target.is_some() => {
                            break 'prepare None;
                        }
                        crate::arena_geometry::RaySample::Hit { .. }
                        | crate::arena_geometry::RaySample::Clear
                        | crate::arena_geometry::RaySample::OutsideDomain => {}
                    }
                }
                let first = crate::arena::combat::hitscan::first_block_along_with_controlled_vehicles(
                    room,
                    attacker,
                    origin,
                    target_center,
                    range.unwrap_or(f32::INFINITY),
                    &controlled,
                );
                if first.is_none_or(|first| {
                    first.target != hit.tank_guid || first.block_hash != hit.block_hash
                }) {
                    generic_rejection = Some((
                        "projectile report does not name the first tank block",
                        format!(
                            "reported {}:{}, first {first:?}",
                            hit.tank_guid, hit.block_hash
                        ),
                    ));
                    break 'prepare None;
                }
                generic_window = reported_shot_interval(
                    &weapon.config,
                    &self.config.combat,
                    garage,
                )
                .map(|interval| ((room_id, attacker, hit.weapon_block_type), interval));
                attacker_pos = origin;
            }
            // A reported projectile can also reach a server-owned summon or
            // deployed turret; Game3020 names it through `tank_guid`.
            let Some(damage) = damage else {
                break 'prepare None;
            };
            // `damage_vs_building` is its own recovered column. A weapon
            // without it has no number to apply to a summon, deployed turret
            // or builder cell, so the module value must not stand in for it.
            let building_damage = equipped_weapon
                .as_ref()
                .and_then(|weapon| self.config.combat.weapon_damage(weapon.weapon_type_id))
                .and_then(|damage| damage.damage_vs_building);
            let placed_guid = target_ticket
                .is_none()
                .then_some(hit.tank_guid)
                .filter(|guid| room.bots.actor(*guid).is_none())
                .filter(|guid| {
                    self.skill_placements
                        .get(&room_id)
                        .is_some_and(|placed| placed.get(*guid).is_some())
                });
            if let Some(guid) = placed_guid {
                if let Some(building_damage) = building_damage {
                    placed_target = Some((guid, building_damage));
                } else {
                    generic_rejection = Some((
                        "reported weapon has no recovered building damage",
                        format!("reported block type {}", hit.weapon_block_type),
                    ));
                }
                break 'prepare None;
            }
            let remote_weapon = remote_target.and(equipped.map(|block| block.id));
            Some((damage, action_type, attacker_pos, target_ticket, remote_weapon))
        };
        if let Some((guid, damage)) = placed_target {
            // A placed object is not a tank block, so its bullet key keeps the
            // target GUID with a zero block hash. The replay check used to run
            // only on the tank path, which let one projectile body drain a
            // summon or turret again on every retransmission.
            let accepted = {
                let room = self
                    .rooms
                    .get_mut(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                room.accept_bullet(attacker, hit.bullet_guid, guid, 0)
            };
            if !accepted {
                return Ok(Vec::new());
            }
            if let Some(placed_hit) = self
                .skill_placements
                .get_mut(&room_id)
                .and_then(|placed| placed.hit(guid, damage))
            {
                if placed_hit.after_hp <= 0.0 {
                    placed_frames = Some(placed_hit.item.destroy_frame());
                } else {
                    placed_frames = placed_state_frame(&placed_hit);
                }
            }
        }
        if let Some((reason, detail)) = hand_gun_note {
            // Hand-gun reports share the 3049 diagnostic set. The key includes
            // the block type, and a block type resolves to one weapon family.
            let key = (room_id, attacker, hit.weapon_block_type, reason);
            if self.auto_gun_notes.insert(key) {
                eprintln!("hand gun hit accepted with skipped check: {reason} ({detail})");
            }
        }
        if let Some((reason, detail)) = hand_gun_rejection {
            let key = (room_id, attacker, hit.weapon_block_type, reason);
            if self.auto_gun_notes.insert(key) {
                eprintln!("hand gun hit not settled: {reason} ({detail})");
            }
            return Ok(Vec::new());
        }
        if let Some((reason, detail)) = generic_rejection {
            let key = (room_id, attacker, hit.weapon_block_type, reason);
            if self.auto_gun_notes.insert(key) {
                eprintln!("projectile hit not settled: {reason} ({detail})");
            }
            return Ok(Vec::new());
        }
        let mut sender_frames = Vec::new();
        if let Some(frame) = placed_frames {
            let recipients: Vec<_> = self
                .rooms
                .get(room_id)
                .map(|room| {
                    room.members
                        .iter()
                        .filter(|(ticket, member)| {
                            member.entered
                                && **ticket != game.ticket
                                && self
                                    .game_sessions
                                    .get(*ticket)
                                    .is_some_and(Option::is_some)
                        })
                        .map(|(ticket, _)| *ticket)
                        .collect()
                })
                .unwrap_or_default();
            for ticket in recipients {
                self.deliver(ticket, vec![frame.clone()])?;
            }
            sender_frames.push(encoded_response(frame));
        }
        let Some((damage, action_type, attacker_pos, target_ticket, remote_weapon)) = prepared else {
            return Ok(sender_frames);
        };
        let now = Instant::now();
        if let Some((window_key, interval)) = hand_gun_window {
            if self
                .auto_gun_last_hit
                .get(&window_key)
                .is_some_and(|last| now.duration_since(*last).as_secs_f32() < interval)
            {
                return Ok(Vec::new());
            }
        }
        if let Some((window_key, interval)) = generic_window {
            if self
                .auto_gun_last_hit
                .get(&window_key)
                .is_some_and(|last| now.duration_since(*last).as_secs_f32() < interval)
            {
                return Ok(Vec::new());
            }
        }
        if let Some(weapon) = remote_weapon {
            let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
            if !room.accept_bullet(attacker, hit.bullet_guid, hit.tank_guid, hit.block_hash) {
                return Ok(Vec::new());
            }
            let Some(applied) = self.remote_bombs.settle_validated_player_hit(
                room_id, room, self.mode_matches.get(&room_id), game, weapon,
                (hit.tank_guid, hit.block_hash), &self.config.combat, now,
            ) else {
                return Ok(Vec::new());
            };
            if let Some((key, _)) = hand_gun_window.or(generic_window) {
                self.auto_gun_last_hit.insert(key, now);
            }
            for frame in applied.frames {
                self.broadcast_room(room_id, frame.clone(), Some(game.ticket))?;
                sender_frames.push(encoded_response(frame));
            }
            return Ok(sender_frames);
        }
        let hit = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if !room.accept_bullet(attacker, hit.bullet_guid, hit.tank_guid, hit.block_hash) {
                return Ok(Vec::new());
            }
            let break_core = mode_active
                || !room.infinite.as_ref().is_some_and(|rules| {
                    rules.phase() == crate::arena_infinite::ArenaPhase::Running
                });
            let outcome = match target_ticket {
                Some(ticket) => room.resolve_member_hit(
                    ticket,
                    hit.block_hash,
                    damage,
                    &action_type,
                    attacker,
                    attacker_pos,
                    break_core,
                    &self.config.combat,
                ),
                None => room.resolve_bot_hit_from(
                    attacker,
                    hit.tank_guid,
                    hit.block_hash,
                    damage,
                    &action_type,
                    break_core,
                    &self.config.combat,
                ),
            };
            let Some(outcome) = outcome else {
                return Ok(Vec::new());
            };
            Some((
                outcome,
                crate::arena_infinite::DamageSource::shot_by(attacker, hit.weapon_block_type),
                unix_millis()? as f64 / 1000.0,
            ))
        };
        if let Some((window_key, _)) = hand_gun_window {
            self.auto_gun_last_hit.insert(window_key, now);
        }
        if let Some((window_key, _)) = generic_window {
            self.auto_gun_last_hit.insert(window_key, now);
        }
        let Some(hit) = hit else {
            return Ok(Vec::new());
        };
        let applied = self.room_hit_tick(room_id, hit.0, hit.1, hit.2)?;
        self.apply_arena_tick(room_id, Some(game.ticket), applied)
    }

    /// Game3023 `s_bullet_hit_shield`: the client names the tank block its
    /// projectile reached (`tank_guid`, `block_guid`) but sends no bullet id.
    /// The block GUID is enough for the original HP settlement, so this hits
    /// the named block exactly once per report.
    fn game_bullet_hit_shield(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let hit = crate::arena::combat::decode_shield_hit(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let attacker = game.player.get() as u64;
        if hit.tank_guid == 0
            || hit.tank_guid == attacker
            || hit.block_guid == 0
            || crate::arena::combat::missile_action::is_player_guided(hit.weapon_block_type)
            || crate::arena::combat::room_settles_player_projectile_damage(hit.weapon_block_type)
            || hit.weapon_block_type == crate::arena::combat::charge_ray_runtime::WEAPON_TYPE
            || hit.weapon_block_type == identity_piercing_ray_3104010::WEAPON_TYPE
            || identity_stage_gatling::owns(game, hit.weapon_block_type)
        {
            return Ok(Vec::new());
        }
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture)
        {
            return Ok(Vec::new());
        }
        let mode_ended = self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended);
        let hit = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                || mode_ended
            {
                return Ok(Vec::new());
            }
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered
                || member.participation != crate::arena::Participation::Combat
                || member.dismantled
            {
                return Ok(Vec::new());
            }
            if room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_INVISIBLE) {
                return Ok(Vec::new());
            }
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let weapon_block = member
                .plan
                .plan
                .iter()
                .find(|block| {
                    block.block_type == hit.weapon_block_type
                        && <[i16; 3]>::try_from(block.position.as_slice())
                            .is_ok_and(|grid| {
                                crate::arena::combat::grid_position_key(grid)
                                    == hit.weapon_hash
                            })
                });
            let weapon = weapon_block.and_then(|block| {
                self.config
                    .combat
                    .weapon(garage, block, EquipmentControl::Player)
            });
            if weapon.as_ref().is_some_and(|weapon| {
                crate::arena::combat::skill_emitter::manages(weapon.weapon_type_id)
                    || crate::arena::combat::emp_trap::venture::manages(hit.weapon_block_type, weapon.weapon_type_id)
                    || identity_airdefence::manages(hit.weapon_block_type, weapon.weapon_type_id)
                    || crate::arena::combat::balloon_bomb::manages(
                        hit.weapon_block_type,
                        weapon.weapon_type_id,
                    )
            }) {
                return Ok(Vec::new());
            }
            let emitter_matches = std::str::from_utf8(&hit.emitter_type)
                .ok()
                .is_some_and(|name| {
                    weapon.as_ref().is_some_and(|weapon| {
                        shield_emitter_matches(
                            name,
                            weapon.weapon_type_id,
                            hit.weapon_block_type,
                        )
                    })
                });
            if !emitter_matches {
                return Ok(Vec::new());
            }
            // Game3023 settles the independent `shield` attribute, never block
            // HP. Only the recovered shield columns count: `attr_subshield_*`
            // (`shield_damage`) or the weapon table's `damage_vs_shield`. The
            // generic `weapon_damage`/`DAMAGE_4020` fallback is HP damage and
            // must not leak into the pool.
            let pool_damage = self
                .config
                .combat
                .shield_damage_for_action(&hit.emitter_type)
                .or_else(|| {
                    weapon.as_ref().and_then(|weapon| {
                        self.config
                            .combat
                            .weapon_damage(weapon.weapon_type_id)
                            .and_then(|damage| damage.damage_vs_shield)
                    })
                });
            let Some(pool_damage) = pool_damage.filter(|damage| *damage > 0) else {
                return Ok(Vec::new());
            };
            let hit_interval = weapon.as_ref().and_then(|weapon| {
                reported_shot_interval(&weapon.config, &self.config.combat, garage)
            });
            let attacker_pos = member.snapshot.pos;
            let now = Instant::now();
            let window_key = (room_id, attacker, hit.weapon_block_type);
            if let Some(interval) = hit_interval
                && self
                    .shield_hit_last
                    .get(&window_key)
                    .is_some_and(|last| now.duration_since(*last).as_secs_f32() < interval)
            {
                return Ok(Vec::new());
            }
            let target_ticket = room
                .members
                .iter()
                .find(|(_, member)| member.player.id.get() as u64 == hit.tank_guid)
                .map(|(ticket, _)| *ticket);
            // A shield report is still a hostile hit: dead competitors and
            // same-team tanks must not drain an ordinary shield pool.
            if !crate::arena::combat::hitscan::targetable_enemy(room, attacker, hit.tank_guid) {
                return Ok(Vec::new());
            }
            // `ult_shield_actions` carries no `attr_subshield_*` and no
            // block-damage action, so a Game3023 against the 3307010 barrier
            // neither drains energy nor lowers the block's HP. Only the
            // `海王盾` family settles damage.
            let block_hash = match target_ticket {
                Some(ticket) => room.members[&ticket]
                    .health
                    .iter()
                    .find(|(_, block)| block.block_guid == hit.block_guid)
                    .filter(|(_, block)| {
                        crate::arena::combat::is_shield_block(block.block_type)
                            && !crate::arena::combat::is_ult_shield_block(block.block_type)
                            && crate::combat_shield::ordinary_shield_capacity(block.block_type)
                                .is_some()
                    })
                    .map(|(hash, _)| *hash),
                None => room.bots.health(hit.tank_guid).and_then(|health| {
                    health
                        .iter()
                        .find(|(_, block)| block.block_guid == hit.block_guid)
                        .filter(|(_, block)| {
                            crate::arena::combat::is_shield_block(block.block_type)
                                && !crate::arena::combat::is_ult_shield_block(block.block_type)
                                && crate::combat_shield::ordinary_shield_capacity(block.block_type)
                                    .is_some()
                        })
                        .map(|(hash, _)| *hash)
                }),
            };
            let Some(block_hash) = block_hash.filter(|block_hash| {
                shield_hit_preflight(
                    room,
                    attacker_pos,
                    hit.tank_guid,
                    *block_hash,
                    weapon.as_ref().and_then(|weapon| weapon.config.max_distance),
                )
            }) else {
                return Ok(Vec::new());
            };
            // The shared routed settlement owns the `IMMUTE`, revive and
            // creative-duel gates; `room_hit_tick` owns reveal/cancel-repair.
            let outcome = match target_ticket {
                Some(ticket) => room.resolve_member_shield_hit(
                    ticket,
                    block_hash,
                    pool_damage,
                    &hit.emitter_type,
                    attacker,
                    attacker_pos,
                    &self.config.combat,
                ),
                None => room.resolve_bot_shield_hit(
                    attacker,
                    hit.tank_guid,
                    block_hash,
                    pool_damage,
                    &hit.emitter_type,
                    &self.config.combat,
                ),
            };
            let Some(outcome) = outcome else {
                return Ok(Vec::new());
            };
            self.shield_hit_last.insert(window_key, now);
            Some((
                outcome,
                crate::arena_infinite::DamageSource::shot_by(attacker, hit.weapon_block_type),
                unix_millis()? as f64 / 1000.0,
            ))
        };
        let Some((outcome, source, hit_at)) = hit else {
            return Ok(Vec::new());
        };
        let applied = self.room_hit_tick(room_id, outcome, source, hit_at)?;
        self.apply_arena_tick(room_id, Some(game.ticket), applied)
    }

    /// Game3053 `s_ice_wall_skill_perform { owner_id:uint64, pos:vector3,
    /// rot:rotation }`. The ice-wall skill component only sends this request
    /// (its `perform_success` is empty), so the placed segments exist solely
    /// because of Game396 `c_create_summon`. One summon id per
    /// `info_skill.summon_list` entry is spawned, each shifted by the matching
    /// `model_offset` step, with `light_hp` as the segment's full HP.
    fn game_place_ice_wall(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some((owner_id, pos, rot)) = decode_placement_pose(payload) else {
            eprintln!("ice wall ignored: undecodable pose");
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let owner = game.player.get() as u64;
        if !pos.iter().chain(rot.iter()).all(|value| value.is_finite()) {
            return Ok(Vec::new());
        }
        // `s_ice_wall_skill_perform.owner_id` is the sender's own id: either
        // the hero guid or the ice-wall block guid, depending on the component
        // owner. Both name a block the sender owns, and nothing else is valid.
        let own_id = owner_id == 0 || owner_id == owner;
        let now = Instant::now();
        let mut output = Vec::new();
        let mut deliveries: Vec<(crate::arena::MemberId, Vec<Vec<u8>>)> = Vec::new();
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let Some(member) = room.members.get_mut(&game.ticket) else {
                return Ok(Vec::new());
            };
            if !member.entered
                || member.participation != crate::arena::Participation::Combat
                || member.dismantled
                || room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
            {
                return Ok(Vec::new());
            }
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let mut wall = None;
            for block in &member.plan.plan {
                if !own_id && block.id != owner_id {
                    continue;
                }
                let Some(weapon) =
                    self.config
                        .combat
                        .weapon(garage, block, EquipmentControl::Player)
                else {
                    continue;
                };
                if weapon.config.skill_type.as_deref() == Some("skill_ice_wall") {
                    wall = Some(weapon);
                    break;
                }
            }
            let Some(wall) = wall else {
                eprintln!("ice wall ignored: no equipped skill_ice_wall block");
                return Ok(Vec::new());
            };
            if room.emp_silence.is_silenced(owner, wall.block_guid, now) {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                    wall.block_guid,
                ))]);
            }
            if wall.config.summon_list.is_empty() {
                eprintln!(
                    "ice wall ignored: skill {} has no summon_list",
                    wall.weapon_type_id
                );
                return Ok(Vec::new());
            }
            // `max_put_distance` is the recovered reach of the placement
            // cursor; the reported point still has to be in front of the tank.
            let reach = wall.config.max_put_distance.unwrap_or(400.0);
            if !crate::arena_skills::within_reach(member.snapshot.pos, pos, reach) {
                eprintln!("ice wall ignored: pose out of reach {reach}");
                return Ok(Vec::new());
            }
            let state = member
                .skills
                .entry(wall.block_guid)
                .or_insert_with(|| crate::arena::combat::SkillState::new(&wall.config, now));
            if !state.direct_start(&wall.config, now) {
                output.push(encoded_response(crate::arena_messages::skill_fail(
                    wall.block_guid,
                )));
                if let Some(body) = state.fuel_message(wall.block_guid) {
                    output.push(encoded_response(body));
                }
                return Ok(output);
            }
            let hp = wall.config.light_hp.unwrap_or(0.0);
            let skin_type = crate::arena_skills::block_skin_type(&member.plan, wall.block_guid);
            let positions = placed_segment_positions(
                pos,
                rot,
                &wall.config.model_offset,
                wall.config.summon_list.len(),
            );
            let mut messages = Vec::new();
            let mut summon_guids = Vec::new();
            for (index, summon_id) in wall.config.summon_list.iter().enumerate() {
                let guid = crate::arena_skills::next_placed_guid();
                summon_guids.push(guid);
                messages.push(crate::arena_messages::create_summon(
                    guid,
                    owner,
                    wall.weapon_type_id,
                    skin_type,
                    *summon_id,
                    hp,
                    positions[index],
                    rot,
                ));
            }
            // `max_maintain_num` is per cast; every cast owns summon_list.len()
            // segments. Older casts of the same block are removed first.
            let limit = crate::arena_skills::maintain_limit(&wall.config, 1)
                * wall.config.summon_list.len();
            let placed = self.skill_placements.entry(room_id).or_default();
            let removed = placed.trim_owner_block(
                owner,
                wall.block_guid,
                limit.saturating_sub(summon_guids.len()),
            );
            for (index, guid) in summon_guids.iter().enumerate() {
                placed.insert(crate::arena_skills::PlacedItem {
                    guid: *guid,
                    owner,
                    block_guid: wall.block_guid,
                    kind: crate::arena_skills::PlacedKind::Summon {
                        summon_id: wall.config.summon_list[index],
                    },
                    pos: positions[index],
                    rot,
                    hp,
                    max_hp: hp,
                    block_hash: None,
                    created: now,
                });
            }
            if let Some(cd) = wall.config.cd.filter(|cd| cd.is_finite() && *cd > 0.0) {
                output.push(encoded_response(crate::arena_messages::skill_cd_start(
                    wall.block_guid,
                    cd,
                )));
            }
            if let Some(body) = state.ammunition_message(wall.block_guid) {
                output.push(encoded_response(body));
            }
            for item in &removed {
                output.push(encoded_response(item.delete_frame()));
            }
            let recipients: Vec<_> = room
                .members
                .iter()
                .filter(|(_, member)| {
                    member.entered && member.participation == crate::arena::Participation::Combat
                })
                .map(|(ticket, member)| (*ticket, member.player.id.get() as u64))
                .collect();
            for (ticket, recipient) in recipients {
                if ticket == game.ticket {
                    continue;
                }
                // Observers must destroy the previous cast before the new
                // Game396 creates the replacement segments.
                let hostile = crate::arena_skills::is_hostile(room, owner, recipient);
                let mut batch: Vec<Vec<u8>> = removed
                    .iter()
                    .map(crate::arena_skills::PlacedItem::delete_frame)
                    .collect();
                batch.extend(messages.iter().cloned());
                batch.push(crate::arena_messages::skill_other_success(wall.block_guid));
                batch.extend(
                    summon_guids
                        .iter()
                        .map(|guid| crate::arena_messages::sync_hostile_summon(*guid, hostile)),
                );
                deliveries.push((ticket, batch));
            }
            output.extend(messages.into_iter().map(encoded_response));
        }
        for (ticket, frames) in deliveries {
            self.deliver(ticket, frames)?;
        }
        Ok(output)
    }

    /// Game5000 `s_create_build_block { weapon_block_id:uint64,
    /// block_type:uint8, coord:vector3, rotation:rotation }`. The builder
    /// skill module only creates a preview collider, so the block and its
    /// collider exist only after Game1620 `c_create_build_block` reaches the
    /// client. The owner needs the same body as every observer.
    fn game_build_block(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some((owner_ref, block_type, coord, rotation)) = decode_build_block(payload) else {
            eprintln!("build block ignored: undecodable request");
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        // The native builder picks cube (0), slope (1) or triangle (2).
        if block_type > 2 || !coord.iter().chain(rotation.iter()).all(|v| v.is_finite()) {
            return Ok(Vec::new());
        }
        let owner = game.player.get() as u64;
        let now = Instant::now();
        let mut output = Vec::new();
        // The native call passes `self.owner.id`, so the id is either the hero
        // guid or the builder block guid; both must name something this member
        // really carries. Creative rooms skip that garage check because the
        // free-build map is the room's own state.
        let own_id = owner_ref == 0 || owner_ref == owner;
        let (message, recipients, scored_block, removed) = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let entered = room.members.get(&game.ticket).is_some_and(|member| {
                member.entered
                    && !member.dismantled
                    && member.participation == crate::arena::Participation::Combat
            });
            if !entered
                || room
                    .infinite
                    .as_ref()
                    .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
            {
                return Ok(Vec::new());
            }
            let mut builder = None;
            if !room.is_creative() {
                let member = room
                    .members
                    .get(&game.ticket)
                    .ok_or(IdentityError::WrongPhase)?;
                let garage = crate::blueprints::garage_mode(member.plan.id);
                builder = member.plan.plan.iter().find_map(|block| {
                    ((own_id || block.id == owner_ref)
                        && self
                            .config
                            .combat
                            .weapon(garage, block, EquipmentControl::Player)
                            .is_some_and(|weapon| {
                                weapon.config.skill_type.as_deref() == Some("skill_block_builder")
                            }))
                    .then(|| {
                        self.config
                            .combat
                            .weapon(garage, block, EquipmentControl::Player)
                            .expect("checked builder weapon")
                    })
                });
            }
            let mut builder_block = None;
            if let Some(weapon) = builder {
                let member = room
                    .members
                    .get_mut(&game.ticket)
                    .ok_or(IdentityError::WrongPhase)?;
                let state = member
                    .skills
                    .entry(weapon.block_guid)
                    .or_insert_with(|| crate::arena::combat::SkillState::new(&weapon.config, now));
                if !state.direct_start(&weapon.config, now) {
                    output.push(encoded_response(crate::arena_messages::skill_fail(
                        weapon.block_guid,
                    )));
                    if let Some(body) = state.fuel_message(weapon.block_guid) {
                        output.push(encoded_response(body));
                    }
                    return Ok(output);
                }
                if let Some(cd) = weapon.config.cd.filter(|cd| cd.is_finite() && *cd > 0.0) {
                    output.push(encoded_response(crate::arena_messages::skill_cd_start(
                        weapon.block_guid,
                        cd,
                    )));
                }
                if let Some(body) = state.ammunition_message(weapon.block_guid) {
                    output.push(encoded_response(body));
                }
                builder_block = Some((weapon.block_guid, weapon.weapon_type_id));
            }
            let block = if room.is_creative() {
                room.place_party_block(coord, rotation, block_type, owner)
            } else {
                if builder_block.is_none() {
                    eprintln!("build block ignored: {owner_ref} is not an owned builder skill");
                    return Ok(Vec::new());
                }
                Some(crate::arena::party_build::BuildBlock {
                    guid: crate::arena_skills::next_placed_guid(),
                    coord,
                    rotation,
                    block_type,
                    owner,
                })
            };
            // An occupied creative cell returns `None`: one placement produces
            // exactly one Game1620 body per room member.
            let Some(block) = block else {
                return Ok(Vec::new());
            };
            let removed = if let Some((builder_guid, weapon_type)) = builder_block {
                let placed = self.skill_placements.entry(room_id).or_default();
                let removed = placed.trim_owner_block(owner, builder_guid, 63);
                // Game1620 carries no HP; the client reads the scene's
                // `block_hp` for the initial state.
                let build_hp = build_block_scene_hp(room.client_match_type());
                placed.insert(crate::arena_skills::PlacedItem {
                    guid: block.guid,
                    owner,
                    block_guid: builder_guid,
                    kind: crate::arena_skills::PlacedKind::BuildBlock { block_type },
                    pos: block.coord,
                    rot: block.rotation,
                    hp: build_hp,
                    max_hp: build_hp,
                    block_hash: crate::arena_skills::build_block_hash(block.coord),
                    created: now,
                });
                let _ = weapon_type;
                removed
            } else {
                Vec::new()
            };
            let message = crate::arena_messages::create_build_block(
                block.guid,
                block.coord,
                block.rotation,
                block.block_type,
                owner,
            );
            let scored_block = (!room.is_creative()).then_some(block.guid);
            let recipients: Vec<_> = room
                .members
                .iter()
                .filter(|(_, member)| {
                    member.entered && member.participation == crate::arena::Participation::Combat
                })
                .map(|(ticket, _)| *ticket)
                .collect();
            (message, recipients, scored_block, removed)
        };
        for item in &removed {
            output.push(encoded_response(item.delete_frame()));
        }
        for ticket in recipients {
            if ticket == game.ticket {
                output.push(encoded_response(message.clone()));
            } else {
                let mut frames: Vec<Vec<u8>> = removed
                    .iter()
                    .map(crate::arena_skills::PlacedItem::delete_frame)
                    .collect();
                frames.push(message.clone());
                self.deliver(ticket, frames)?;
            }
        }
        if let Some(block_guid) = scored_block {
            let now = unix_millis()? as f64 / 1000.0;
            let tick = self
                .mode_matches
                .get_mut(&room_id)
                .map(|mode| mode.record_block(owner, block_guid, now));
            if let Some(tick) = tick
                && (!tick.frames.is_empty() || !tick.revivals.is_empty() || tick.ended)
            {
                output.extend(self.apply_arena_tick(room_id, Some(game.ticket), tick)?);
            }
        }
        Ok(output)
    }

    /// Game3045 `s_tank_projection_skill_perform { owner_id:uint64,
    /// pos:vector3, rot:rotation }`. `info_skill.tank_type_dict` selects the
    /// recovered `info_tank_conf` row; Game540 with a non-zero `master_guid`
    /// makes the client register the entity in `module.projection_tank` and
    /// bind it to the caster's team.
    fn game_place_tank_projection(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some((owner_id, pos, rot)) = crate::arena_skills::decode_placement_pose(payload) else {
            eprintln!("tank projection ignored: undecodable pose");
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let owner = game.player.get() as u64;
        let own_id = owner_id == 0 || owner_id == owner;
        let now = Instant::now();
        let mut output = Vec::new();
        let mut deliveries: Vec<(crate::arena::MemberId, Vec<Vec<u8>>)> = Vec::new();
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
            {
                return Ok(Vec::new());
            }
            let team = arena_skills::team_of(room, owner);
            let Some(member) = room.members.get_mut(&game.ticket) else {
                return Ok(Vec::new());
            };
            if !member.entered
                || member.participation != crate::arena::Participation::Combat
                || member.dismantled
            {
                return Ok(Vec::new());
            }
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let mut projection = None;
            for block in &member.plan.plan {
                if !own_id && block.id != owner_id {
                    continue;
                }
                let Some(weapon) =
                    self.config
                        .combat
                        .weapon(garage, block, EquipmentControl::Player)
                else {
                    continue;
                };
                if weapon.config.skill_type.as_deref() == Some("skill_tank_projection") {
                    projection = Some(weapon);
                    break;
                }
            }
            let Some(projection) = projection else {
                eprintln!("tank projection ignored: no equipped skill_tank_projection block");
                return Ok(Vec::new());
            };
            if room.emp_silence.is_silenced(owner, projection.block_guid, now) {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                    projection.block_guid,
                ))]);
            }
            let reach = projection.config.max_put_distance.unwrap_or(400.0);
            if !arena_skills::within_reach(member.snapshot.pos, pos, reach) {
                eprintln!("tank projection ignored: pose out of reach {reach}");
                return Ok(Vec::new());
            }
            let skin_type = arena_skills::block_skin_type(&member.plan, projection.block_guid);
            let Some(tank_type) = arena_skills::projection_tank_type(&projection.config, skin_type)
            else {
                eprintln!(
                    "tank projection ignored: skill {} has no tank_type_dict",
                    projection.weapon_type_id
                );
                return Ok(Vec::new());
            };
            let guid = arena_skills::next_placed_guid();
            let frames = match arena_skills::projection_frames(
                guid,
                owner,
                tank_type,
                team,
                pos,
                rot,
                &self.config.combat,
                garage,
                skin_type,
            ) {
                Ok(frames) => frames,
                Err(()) => {
                    eprintln!(
                        "tank projection ignored: info_tank_conf row {tank_type} is not recoverable"
                    );
                    return Ok(Vec::new());
                }
            };
            let state = member
                .skills
                .entry(projection.block_guid)
                .or_insert_with(|| crate::arena::combat::SkillState::new(&projection.config, now));
            if !state.direct_start(&projection.config, now) {
                output.push(encoded_response(crate::arena_messages::skill_fail(
                    projection.block_guid,
                )));
                if let Some(body) = state.fuel_message(projection.block_guid) {
                    output.push(encoded_response(body));
                }
                return Ok(output);
            }
            let limit = arena_skills::maintain_limit(&projection.config, 1);
            let robot_hp =
                arena_skills::projection_total_hp(tank_type, &self.config.combat, garage)
                    .unwrap_or(0.0);
            let placed = self.skill_placements.entry(room_id).or_default();
            let removed =
                placed.trim_owner_block(owner, projection.block_guid, limit.saturating_sub(1));
            placed.insert(arena_skills::PlacedItem {
                guid,
                owner,
                block_guid: projection.block_guid,
                kind: arena_skills::PlacedKind::Projection { tank_type },
                pos,
                rot,
                hp: robot_hp,
                max_hp: robot_hp,
                block_hash: None,
                created: now,
            });
            if let Some(cd) = projection
                .config
                .cd
                .filter(|cd| cd.is_finite() && *cd > 0.0)
            {
                output.push(encoded_response(crate::arena_messages::skill_cd_start(
                    projection.block_guid,
                    cd,
                )));
            }
            if let Some(body) = state.ammunition_message(projection.block_guid) {
                output.push(encoded_response(body));
            }
            for item in &removed {
                output.push(encoded_response(item.delete_frame()));
            }
            output.extend(frames.iter().cloned().map(encoded_response));
            let recipients: Vec<_> = room
                .members
                .iter()
                .filter(|(_, member)| {
                    member.entered && member.participation == crate::arena::Participation::Combat
                })
                .map(|(ticket, _)| *ticket)
                .collect();
            for ticket in recipients {
                if ticket == game.ticket {
                    continue;
                }
                let mut batch: Vec<Vec<u8>> = removed
                    .iter()
                    .map(arena_skills::PlacedItem::delete_frame)
                    .collect();
                batch.extend(frames.iter().cloned());
                batch.push(crate::arena_messages::skill_other_success(
                    projection.block_guid,
                ));
                deliveries.push((ticket, batch));
            }
        }
        for (ticket, frames) in deliveries {
            self.deliver(ticket, frames)?;
        }
        Ok(output)
    }

    /// Game5041 `s_bomb_self { tank_guid:uint64, block_guid:uint64 }`. The
    /// native component sends this from `on_touch_start`; accept only the
    /// sender's own equipped bomb-self block, then start the recovered cooldown
    /// and republish the owner's skill state.
    fn game_bomb_self(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let now = Instant::now();
        if !game.leaving_arena {
            let mut remote_bombs = std::mem::take(&mut self.remote_bombs);
            let routed = self.route_remote_bomb_detonation(&mut remote_bombs, game, payload, now);
            self.remote_bombs = remote_bombs;
            if let Some(dispatch) = routed? {
                return Ok(dispatch.frames);
            }
        }
        let Some((tank, block)) = arena_skills::decode_bomb_self(payload) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena || tank != game.player.get() as u64 {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let mut output = Vec::new();
        let mut observers = Vec::new();
        let recipients: Vec<crate::arena::MemberId>;
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let Some(member) = room.members.get_mut(&game.ticket) else {
                return Ok(Vec::new());
            };
            if !member.entered
                || member.participation != crate::arena::Participation::Combat
                || member.dismantled
            {
                return Ok(Vec::new());
            }
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let Some(equipped) = member
                .plan
                .plan
                .iter()
                .find(|candidate| candidate.id == block)
                .and_then(|candidate| {
                    self.config
                        .combat
                        .weapon(garage, candidate, EquipmentControl::Player)
                })
            else {
                return Ok(Vec::new());
            };
            if equipped.config.skill_type.as_deref() != Some("skill_bomb_self") {
                return Ok(Vec::new());
            }
            let state = member
                .skills
                .entry(block)
                .or_insert_with(|| crate::arena::combat::SkillState::new(&equipped.config, now));
            if !state.direct_start(&equipped.config, now) {
                output.push(encoded_response(crate::arena_messages::skill_fail(block)));
                return Ok(output);
            }
            if let Some(cd) = equipped.config.cd.filter(|cd| cd.is_finite() && *cd > 0.0) {
                output.push(encoded_response(crate::arena_messages::skill_cd_start(
                    block, cd,
                )));
            }
            if let Some(body) = state.ammunition_message(block) {
                output.push(encoded_response(body));
            }
            observers.push(crate::arena_messages::skill_other_success(block));
            recipients = room
                .members
                .iter()
                .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                .map(|(ticket, _)| *ticket)
                .collect();
        }
        for ticket in recipients {
            self.deliver(ticket, observers.clone())?;
        }
        Ok(output)
    }

    /// Game3035 `s_aim_threat_player { weapon_ent_id:uint64,
    /// player_ids:uint64[], begin:uint8 }`. Tracker modules raise/lower the
    /// aimed enemy's lock warning. The aimed members receive Game1040 with the
    /// aiming tank and the owning weapon block.
    fn game_aim_threat(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some((weapon, players, begin)) = arena_skills::decode_aim_threat(payload) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(Vec::new());
        };
        let Some(member) = room.members.get(&game.ticket) else {
            return Ok(Vec::new());
        };
        if !member.entered || member.dismantled {
            return Ok(Vec::new());
        }
        let source = game.player.get() as u64;
        if room.has_spec_perm(source, crate::combat_status::COMBAT_SPEC_INVISIBLE)
            || room.has_spec_perm(source, crate::combat_status::COMBAT_SPEC_LOCK_BAN)
        {
            return Ok(Vec::new());
        }
        let garage = crate::blueprints::garage_mode(member.plan.id);
        if !member.plan.plan.iter().any(|candidate| {
            candidate.id == weapon
                && self
                    .config
                    .combat
                    .weapon(garage, candidate, EquipmentControl::Player)
                    .is_some_and(|weapon| {
                        weapon.config.skill_type.as_deref() == Some("skill_tracker")
                    })
        }) {
            return Ok(Vec::new());
        }
        let body = crate::arena_messages::aim_threat_player(source, weapon, begin);
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| {
                **ticket != game.ticket
                    && member.entered
                    && players.contains(&(member.player.id.get() as u64))
                    && !room.has_spec_perm(
                        member.player.id.get() as u64,
                        crate::combat_status::COMBAT_SPEC_LOCK_FREE,
                    )
                    && !room.has_spec_perm(
                        member.player.id.get() as u64,
                        crate::combat_status::COMBAT_SPEC_INVISIBLE,
                    )
            })
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in recipients {
            self.deliver(ticket, vec![body.clone()])?;
        }
        Ok(Vec::new())
    }

    /// The owned entity animation uses Game338. Aircraft pose has its own
    /// active-window admission and is relayed as Game370.
    fn game_relay_skill_entity(
        &mut self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let out_id = match message_id {
            3047 => 338,
            3048 => return self.game_bomb_plane_pose(game, payload),
            _ => return Ok(Vec::new()),
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let owner = game.player.get() as u64;
        let valid = {
            let Some(room) = self.rooms.get(room_id) else {
                return Ok(Vec::new());
            };
            let Some(member) = room.members.get(&game.ticket) else {
                return Ok(Vec::new());
            };
            if !member.entered {
                return Ok(Vec::new());
            }
            let guid = crate::fields::read_u64(payload).map(|(guid, _)| guid);
            guid.is_some_and(|guid| {
                guid == owner
                    || self
                        .skill_placements
                        .get(&room_id)
                        .and_then(|placed| placed.get(guid))
                        .is_some_and(|item| item.owner == owner)
            })
        };
        if !valid {
            return Ok(Vec::new());
        }
        let body = response(out_id, payload.to_vec())?;
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .map(|room| {
                room.members
                    .iter()
                    .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect()
            })
            .unwrap_or_default();
        for ticket in recipients {
            self.deliver_frames(ticket, vec![body.clone()])?;
        }
        Ok(Vec::new())
    }

    /// Game5125 `s_perform_trumpet { block_id:uint64 }`. The sound is
    /// client-side; the server only accepts the owned block and republishes
    /// success so other clients animate the speaker.
    fn game_perform_trumpet(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some(block) = arena_skills::decode_guid(payload) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let recipients: Vec<_> = {
            let Some(room) = self.rooms.get(room_id) else {
                return Ok(Vec::new());
            };
            let Some(member) = room.members.get(&game.ticket) else {
                return Ok(Vec::new());
            };
            let garage = crate::blueprints::garage_mode(member.plan.id);
            if !member.plan.plan.iter().any(|candidate| {
                candidate.id == block
                    && self
                        .config
                        .combat
                        .weapon(garage, candidate, EquipmentControl::Player)
                        .is_some_and(|weapon| {
                            weapon.config.skill_type.as_deref() == Some("skill_trumpet")
                        })
            }) {
                return Ok(Vec::new());
            }
            room.members
                .iter()
                .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                .map(|(ticket, _)| *ticket)
                .collect()
        };
        // The native client already plays the local sound in
        // `component_skill_trumpet.on_touch_start`; 2051 tells every *other*
        // client which sound the owned block uses. The sender is excluded so
        // the local sound is not restarted by the relay. 2053 needs a
        // persisted duration the NXS literal tables do not provide, so it is
        // not emitted.
        let sound = self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .and_then(|member| crate::identity_instruments::trumpet_sound(&member.plan, block));
        let body = crate::arena_messages::skill_other_success(block);
        let sound_body = sound.map(|(sound_id, sound_type)| {
            crate::arena_messages::encode_play_trumpet_sound(
                game.player.get() as u64,
                sound_id,
                block,
                sound_type,
            )
        });
        for ticket in recipients {
            let mut frames = vec![body.clone()];
            if let Some(sound) = &sound_body {
                frames.push(sound.clone());
            }
            self.deliver(ticket, frames)?;
        }
        Ok(Vec::new())
    }

    /// Resolve the recovered `skill_type` of one owned block. `None` means the
    /// block is not part of the member's live plan or the catalog cannot price
    /// it; callers then leave the request on the existing generic path.
    fn arena_block_skill_type(
        &self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        block: u64,
    ) -> Option<String> {
        use crate::arena::combat::EquipmentControl;
        let room = self.rooms.get(room_id)?;
        let member = room.members.get(&ticket)?;
        let candidate = member.plan.plan.iter().find(|candidate| candidate.id == block)?;
        let weapon = self.config.combat.weapon(
            crate::blueprints::garage_mode(member.plan.id),
            candidate,
            EquipmentControl::Player,
        )?;
        weapon.config.skill_type.clone()
    }

    /// Frames produced by the recovered tool modules on `3041`. Each entry says
    /// whether the sender also receives the frame; the rest of the room always
    /// does.
    fn skill_instrument_events(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        block: u64,
    ) -> Result<Vec<(bool, Vec<u8>)>, IdentityError> {
        let Some(skill_type) = self.arena_block_skill_type(room_id, ticket, block) else {
            return Ok(Vec::new());
        };
        match skill_type.as_str() {
            "skill_data_storage" => self.pick_up_data_storage_kit(room_id, ticket),
            _ => Ok(Vec::new()),
        }
    }

    /// The storage tool's first phase borrows the private room's ordinary repair-kit range.
    fn pick_up_data_storage_kit(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
    ) -> Result<Vec<(bool, Vec<u8>)>, IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        let Some(room) = self.rooms.get_mut(room_id) else {
            return Ok(Vec::new());
        };
        let (position, carried) = {
            let Some(member) = room.members.get(&ticket) else {
                return Ok(Vec::new());
            };
            if !member.entered || member.dismantled {
                return Ok(Vec::new());
            }
            (member.snapshot.pos, member.carried_repair_kit)
        };
        if carried.is_some() {
            return Ok(Vec::new());
        }
        let Some(kit_guid) = room
            .repair_kits
            .iter()
            .filter(|kit| kit.ready(now))
            .filter(|kit| {
                (kit.position[0] - position[0]).powi(2) + (kit.position[2] - position[2]).powi(2)
                    <= crate::arena::REPAIR_KIT_TRIGGER_DISTANCE.powi(2)
            })
            .min_by(|left, right| {
                let distance = |kit: &crate::arena::RepairKit| {
                    (kit.position[0] - position[0]).powi(2)
                        + (kit.position[2] - position[2]).powi(2)
                };
                distance(left).total_cmp(&distance(right))
            })
            .map(|kit| kit.guid)
        else {
            return Ok(Vec::new());
        };
        if !room.consume_repair_kit(kit_guid, now) {
            return Ok(Vec::new());
        }
        if let Some(member) = room.members.get_mut(&ticket) {
            member.carried_repair_kit = Some(kit_guid);
        }
        Ok(vec![(
            true,
            crate::arena_messages::encode_repair_kit_status(
                kit_guid,
                crate::arena::REPAIR_KIT_STATUS_COOLING,
            ),
        )])
    }

    /// `s_skill_cancel` (1036) stops the observers' trumpet sound with 2052.
    fn cancel_instrument_events(
        &mut self,
        room_id: crate::arena::RoomId,
        ticket: crate::arena::MemberId,
        block: u64,
    ) -> Result<Vec<(bool, Vec<u8>)>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some(skill_type) = self.arena_block_skill_type(room_id, ticket, block) else {
            return Ok(Vec::new());
        };
        if skill_type != "skill_trumpet" {
            return Ok(Vec::new());
        }
        let Some(room) = self.rooms.get(room_id) else {
            return Ok(Vec::new());
        };
        let Some(member) = room.members.get(&ticket) else {
            return Ok(Vec::new());
        };
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let is_trumpet = member.plan.plan.iter().any(|candidate| {
            candidate.id == block
                && self
                    .config
                    .combat
                    .weapon(garage, candidate, EquipmentControl::Player)
                    .is_some_and(|weapon| {
                        weapon.config.skill_type.as_deref() == Some("skill_trumpet")
                    })
        });
        if !is_trumpet {
            return Ok(Vec::new());
        }
        let Some((sound_id, _)) = crate::identity_instruments::trumpet_sound(&member.plan, block)
        else {
            return Ok(Vec::new());
        };
        Ok(vec![(
            false,
            crate::arena_messages::encode_stop_trumpet_sound(
                member.player.id.get() as u64,
                sound_id,
                block,
            ),
        )])
    }

    /// Game1038 `s_request_skill_keep_alive { block_guid:uint64 }`. The
    /// heartbeat keeps a held trumpet/charge skill alive; it has no response.
    fn game_skill_keep_alive(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some(block) = arena_skills::decode_guid(payload) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .is_some_and(|member| {
                member
                    .plan
                    .plan
                    .iter()
                    .any(|candidate| candidate.id == block)
            })
        {
            // Accepted: the phase timer is client-owned.
        }
        Ok(Vec::new())
    }

    /// Client2game 1044 `s_sync_ejection_core_state { guid:uint64,
    /// state:uint8 }`; answer with game2client 516.
    fn game_ejection_core_state(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let Some((guid, state)) = arena_skills::decode_ejection_state(payload) else {
            return Ok(Vec::new());
        };
        if game.leaving_arena || guid != game.player.get() as u64 {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let body = crate::arena_messages::sync_ejection_state(guid, state);
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .map(|room| {
                room.members
                    .iter()
                    .filter(|(_, member)| member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect()
            })
            .unwrap_or_default();
        for ticket in recipients {
            if ticket != game.ticket {
                self.deliver(ticket, vec![body.clone()])?;
            }
        }
        Ok(vec![encoded_response(body)])
    }

    /// Load the owner's latest persisted map when the first player enters a
    /// creative room. An existing in-memory session is never replaced, so every
    /// member of the same room shares one map.
    fn ensure_party_build_session(
        &mut self,
        room_id: crate::arena::RoomId,
        owner: PlayerId,
    ) -> Result<(), IdentityError> {
        let (scene_id, existing) = match self.rooms.get(room_id) {
            Some(room) if room.is_creative() => {
                (u64::from(room.map_scene_id()), room.party_build.is_some())
            }
            _ => return Ok(()),
        };
        if existing {
            return Ok(());
        }
        let record = self
            .store
            .latest_party_map(owner, scene_id as u32)
            .map_err(IdentityError::Store)?;
        let session = match record {
            Some(record) => {
                let blocks =
                    crate::arena::party_build::decode_blocks(&record.blocks).unwrap_or_default();
                crate::arena::party_build::BuildSession::restore(
                    scene_id,
                    Some(record.name),
                    blocks,
                )
            }
            None => crate::arena::party_build::BuildSession::empty(scene_id),
        };
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.party_build = Some(session);
        }
        Ok(())
    }

    /// Game3224 `s_save_party { party_name:string, party_introduction:string,
    /// common_config:string, game_type_config:string, auto:uint8 }`. In a party
    /// editor this updates the persisted party record and echoes Game2173; in a
    /// 300/301 creative room the legacy owner-scoped map save stays intact.
    fn game_save_party(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let save = crate::party_messages::decode_save_party(payload)
            .map_err(|_| IdentityError::Protocol)?;
        if let Some(party_id) = game.party_editor {
            if !game
                .arena
                .and_then(|id| self.rooms.get(id))
                .is_some_and(|room| room.match_type == 2001 && room.party_editor == Some(party_id))
            {
                return Ok(Vec::new());
            }
            let Some(record) = self.load_party_record(party_id)? else {
                return Ok(Vec::new());
            };
            if record.owner != game.player.get() as u64 {
                return Ok(Vec::new());
            }
            self.parties
                .apply_save(
                    party_id,
                    &save.name,
                    &save.introduction,
                    &save.common_config,
                    &save.game_type_config,
                    now_seconds(),
                )
                .map_err(|_| IdentityError::Protocol)?;
            let record = self
                .parties
                .get(party_id)
                .expect("apply_save kept the existing party row")
                .clone();
            self.persist_party_record(&record)?;
            return Ok(vec![encoded_response(
                crate::party_messages::encode_sync_party_setting(
                    &record.name,
                    &record.introduction,
                    record.party_id,
                    0,
                    &record.common_config,
                    &record.game_type_config,
                )
                .map_err(|_| IdentityError::Protocol)?,
            )]);
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        let (scene_id, normalized) = {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            if !room.is_creative() || !room.members.contains_key(&game.ticket) {
                return Ok(Vec::new());
            }
            (
                room.map_scene_id(),
                crate::arena::party_build::normalize_map_name(save.name.as_bytes()),
            )
        };
        let name = normalized.unwrap_or_else(|| format!("party-{scene_id}"));
        let blocks = match self
            .rooms
            .get_mut(room_id)
            .and_then(|room| room.party_build.as_mut())
        {
            Some(session) => {
                let blocks = session.encode();
                session.set_map_name(Some(name.clone()));
                blocks
            }
            None => return Ok(Vec::new()),
        };
        self.store
            .save_party_map(game.player, &name, scene_id, &blocks)
            .map_err(IdentityError::Store)?;
        Ok(Vec::new())
    }
    /// Game3049 `s_auto_gun_hit_target`: the native auto gun
    /// (`weapon_auto_shoot` / `weapon_big_auto_gun`) reports the block its
    /// turret hit. Without this branch the private server dropped every turret
    /// hit, so auto guns looked silent in a match. Settlement mirrors Game3020
    /// and observers get Game373 `c_auto_gun_performance`.
    fn game_auto_gun_hit(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let Some(hit) = decode_auto_gun_hit(payload) else {
            eprintln!("auto gun hit ignored: undecodable report");
            return Ok(Vec::new());
        };
        let AutoGunHit {
            weapon_block_type,
            hit_tank,
            hit_block_hash,
            is_shield,
        } = hit;
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if game.leaving_arena || hit_tank == 0 {
            return Ok(Vec::new());
        }
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture)
        {
            return Ok(Vec::new());
        }
        let attacker = game.player.get() as u64;
        if hit_tank == attacker {
            return Ok(Vec::new());
        }
        // Native shield/hull flags occupy the top bits of the uint64 field;
        // only the 30-bit grid position is a health-map key.
        let block_hash =
            (hit_block_hash as u32) & crate::arena::combat::BLOCK_POSITION_MASK;
        let mode_ended = self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended);

        let mut rejection: Option<(&'static str, String)> = None;
        let mut note: Option<(&'static str, String)> = None;
        let prepared = 'prepare: {
            let room = self
                .rooms
                .get(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended)
                || mode_ended
            {
                return Ok(Vec::new());
            }
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered
                || member.participation != crate::arena::Participation::Combat
                || member.dismantled
            {
                return Ok(Vec::new());
            }
            let Some(block) = member
                .plan
                .plan
                .iter()
                .find(|block| block.block_type == weapon_block_type)
            else {
                rejection = Some((
                    "attacker has no equipped block of the reported type",
                    format!("reported block type {weapon_block_type}"),
                ));
                break 'prepare None;
            };
            let garage = crate::blueprints::garage_mode(member.plan.id);
            let Some(weapon) = self
                .config
                .combat
                .weapon(garage, block, EquipmentControl::Player)
            else {
                rejection = Some((
                    "reported block has no recovered weapon row",
                    format!("reported block type {weapon_block_type}"),
                ));
                break 'prepare None;
            };
            if !is_auto_gun_skill(&weapon.config) {
                rejection = Some((
                    "reported block is not an auto gun",
                    format!(
                        "block {} resolves to skill {:?}",
                        weapon_block_type,
                        weapon.config.skill_type.as_deref()
                    ),
                ));
                break 'prepare None;
            }
            if room.has_spec_perm(
                attacker,
                crate::combat_status::COMBAT_SPEC_CANT_AUTO_SHOOT,
            ) || room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_INVISIBLE)
                || room.has_spec_perm(attacker, crate::combat_status::COMBAT_SPEC_LOCK_BAN)
            {
                rejection = Some((
                    "auto gun is disabled by the attacker's active buff",
                    format!("attacker {attacker}"),
                ));
                break 'prepare None;
            }
            let Some(range) = weapon
                .config
                .max_distance
                .filter(|value| value.is_finite() && *value > 0.0)
                .or_else(|| (weapon_block_type == 4020).then_some(AUTO_GUN_MAX_DISTANCE_4020))
            else {
                rejection = Some((
                    "auto gun has no recovered max_distance",
                    format!("block {weapon_block_type}"),
                ));
                break 'prepare None;
            };
            let (target_center, target_ticket, target_block) = if let Some(target) = room
                .members
                .values()
                .find(|member| member.player.id.get() as u64 == hit_tank)
            {
                let Some(target_block) = target.health.get(&block_hash).cloned() else {
                    return Ok(Vec::new());
                };
                if !target.entered
                    || target.participation != crate::arena::Participation::Combat
                {
                    return Ok(Vec::new());
                }
                (
                    crate::arena::volley::block_world_position(target.snapshot, block_hash),
                    room.members
                        .iter()
                        .find(|(_, member)| member.player.id.get() as u64 == hit_tank)
                        .map(|(ticket, _)| *ticket),
                    target_block,
                )
            } else if let Some(target) = room.bots.actor(hit_tank) {
                let Some(target_block) = room
                    .bots
                    .health(hit_tank)
                    .and_then(|health| health.get(&block_hash).cloned())
                else {
                    return Ok(Vec::new());
                };
                (
                    crate::arena::volley::block_world_position(target.snapshot(), block_hash),
                    None,
                    target_block,
                )
            } else {
                return Ok(Vec::new());
            };
            if !crate::arena::combat::hitscan::targetable_enemy(room, attacker, hit_tank) {
                rejection = Some((
                    "auto-gun target is not an alive enemy",
                    format!("target {hit_tank}"),
                ));
                break 'prepare None;
            }
            if room.has_spec_perm(
                hit_tank,
                crate::combat_status::COMBAT_SPEC_LOCK_FREE,
            ) || room.has_spec_perm(hit_tank, crate::combat_status::COMBAT_SPEC_INVISIBLE)
            {
                rejection = Some((
                    "auto gun target is not lockable",
                    format!("target {hit_tank}"),
                ));
                break 'prepare None;
            }
            let origin = match <[i16; 3]>::try_from(block.position.as_slice()) {
                Ok(grid) => crate::arena::volley::block_world_position(
                    member.snapshot,
                    crate::arena::combat::grid_position_key(grid),
                ),
                Err(_) => member.snapshot.pos,
            };
            let delta = [
                target_center[0] - origin[0],
                target_center[1] - origin[1],
                target_center[2] - origin[2],
            ];
            let distance = delta.iter().map(|value| value * value).sum::<f32>().sqrt();
            if !distance.is_finite() || distance <= 1e-4 {
                rejection = Some((
                    "auto-gun target position is degenerate",
                    format!("distance {distance}"),
                ));
                break 'prepare None;
            }
            if distance > range {
                rejection = Some((
                    "auto-gun target is outside recovered range",
                    format!("distance {distance:.2} > max_distance {range:.2}"),
                ));
                break 'prepare None;
            }
            if let Some(geometry) = room.geometry.as_deref() {
                match geometry.raycast(origin, delta, distance) {
                    crate::arena_geometry::RaySample::Hit {
                        distance: wall_distance,
                        ..
                    } if wall_distance + 0.05 < distance => {
                        rejection = Some((
                            "scene geometry blocks the auto-gun ray",
                            format!(
                                "wall {wall_distance:.2} < target {distance:.2}"
                            ),
                        ));
                        break 'prepare None;
                    }
                    crate::arena_geometry::RaySample::OutsideDomain => {
                        note = Some((
                            "scene geometry outside domain; occlusion check skipped",
                            format!("origin {origin:?} target {target_center:?}"),
                        ));
                    }
                    crate::arena_geometry::RaySample::Hit { .. }
                    | crate::arena_geometry::RaySample::Clear => {}
                }
            } else {
                note = Some((
                    "room has no scene geometry; occlusion check skipped",
                    format!("room {room_id}"),
                ));
            }
            let target_is_shield =
                crate::arena::combat::is_shield_block(target_block.block_type);
            // The ult barrier has no shield-damage or block-damage action, so
            // an auto-gun hit on it settles nothing.
            if crate::arena::combat::is_ult_shield_block(target_block.block_type) {
                rejection = Some((
                    "ult shield absorbs the auto-gun hit without block damage",
                    format!("block_type={}", target_block.block_type),
                ));
                break 'prepare None;
            }
            if is_shield && !target_is_shield {
                rejection = Some((
                    "auto-gun shield flag does not match the target block",
                    format!(
                        "is_shield={is_shield} block_type={}",
                        target_block.block_type
                    ),
                ));
                break 'prepare None;
            }
            // A shield block is a collision surface in front of the hull even
            // when its projected barrier is closed, so the first-block ray
            // only applies to non-shield blocks.
            if !target_is_shield
                && let Some(first) = crate::arena::combat::hitscan::first_block_along(
                    room,
                    attacker,
                    origin,
                    target_center,
                    range,
                )
                && (first.target != hit_tank || first.block_hash != block_hash)
            {
                rejection = Some((
                    "auto-gun report does not name the first tank block",
                    format!(
                        "reported {}:{block_hash}, first {}:{}",
                        hit_tank, first.target, first.block_hash
                    ),
                ));
                break 'prepare None;
            }
            let damage_action = self
                .config
                .combat
                .damage_action_id(weapon.weapon_type_id)
                .or_else(|| self.config.combat.damage_action_id(weapon_block_type))
                .unwrap_or("damage_4020");
            // A shield target consumes only the recovered shield columns; the
            // `DAMAGE_4020` compatibility fallback is HP damage and must not
            // reach the pool. The action row resolves the server-performed
            // emitter first (`damage_1062 -> fake_raycast_emit_1062 = 330`);
            // the weapon-level column stays as the older fallback. A shield
            // hit with no recovered shield damage is rejected instead of being
            // turned into hull damage.
            let pool_damage = if target_is_shield {
                let Some(damage) = self
                    .config
                    .combat
                    .shield_damage_for_action(damage_action.as_bytes())
                    .or_else(|| {
                        self.config
                            .combat
                            .shield_damage(weapon.weapon_type_id)
                    })
                    .or_else(|| {
                        self.config
                            .combat
                            .weapon_damage(weapon.weapon_type_id)
                            .and_then(|damage| damage.damage_vs_shield)
                    })
                    .filter(|damage| *damage > 0)
                else {
                    rejection = Some((
                        "auto-gun shield hit has no recovered shield damage",
                        format!("block {weapon_block_type}"),
                    ));
                    break 'prepare None;
                };
                Some(damage)
            } else {
                None
            };
            let damage = if target_is_shield {
                0
            } else {
                weapon
                    .config
                    .damage
                    .unwrap_or(crate::arena::combat::DAMAGE_4020)
            };
            Some((
                damage,
                pool_damage,
                damage_action.as_bytes().to_vec(),
                auto_gun_interval(&weapon.config, &self.config.combat, garage),
                origin,
                target_ticket,
            ))
        };
        if let Some((reason, detail)) = note {
            let key = (room_id, attacker, weapon_block_type, reason);
            if self.auto_gun_notes.insert(key) {
                eprintln!("auto gun hit accepted with skipped check: {reason} ({detail})");
            }
        }
        if let Some((reason, detail)) = rejection {
            let key = (room_id, attacker, weapon_block_type, reason);
            if self.auto_gun_notes.insert(key) {
                eprintln!("auto gun hit not settled: {reason} ({detail})");
            }
            return Ok(Vec::new());
        }
        let Some((damage, pool_damage, action_type, interval, origin, target_ticket)) = prepared
        else {
            return Ok(Vec::new());
        };
        let now = Instant::now();
        let window_key = (room_id, attacker, weapon_block_type);
        if self
            .auto_gun_last_hit
            .get(&window_key)
            .is_some_and(|last| now.duration_since(*last).as_secs_f32() < interval)
        {
            return Ok(Vec::new());
        }
        let (hit, recipients) = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            if let Some(pool_damage) = pool_damage {
                // The routed shield settlement owns the `IMMUTE`, revive and
                // creative-duel gates; `room_hit_tick` owns reveal and
                // repair cancellation, so this path matches the HP path.
                let outcome = match target_ticket {
                    Some(ticket) => room.resolve_member_shield_hit(
                        ticket,
                        block_hash,
                        pool_damage,
                        &action_type,
                        attacker,
                        origin,
                        &self.config.combat,
                    ),
                    None => room.resolve_bot_shield_hit(
                        attacker,
                        hit_tank,
                        block_hash,
                        pool_damage,
                        &action_type,
                        &self.config.combat,
                    ),
                };
                let Some(outcome) = outcome else {
                    return Ok(Vec::new());
                };
                (
                    Some((
                        outcome,
                        crate::arena_infinite::DamageSource::shot_by(
                            attacker,
                            weapon_block_type,
                        ),
                        unix_millis()? as f64 / 1000.0,
                    )),
                    Vec::new(),
                )
            } else {
                let attacker_pos = origin;
                let rules_running = room.infinite.as_ref().is_some_and(|rules| {
                    rules.phase() == crate::arena_infinite::ArenaPhase::Running
                });
                let outcome = match target_ticket {
                    Some(ticket) => room.resolve_member_hit(
                        ticket,
                        block_hash,
                        damage,
                        &action_type,
                        attacker,
                        attacker_pos,
                        !rules_running,
                        &self.config.combat,
                    ),
                    None => room.resolve_bot_hit_from(
                        attacker,
                        hit_tank,
                        block_hash,
                        damage,
                        &action_type,
                        !rules_running,
                        &self.config.combat,
                    ),
                };
                let Some(outcome) = outcome else {
                    return Ok(Vec::new());
                };
                let applied = (
                    outcome,
                    crate::arena_infinite::DamageSource::shot_by(attacker, weapon_block_type),
                    unix_millis()? as f64 / 1000.0,
                );
                let recipients: Vec<_> = room
                    .members
                    .iter()
                    .filter(|(ticket, member)| {
                        **ticket != game.ticket
                            && member.entered
                            && member.participation == crate::arena::Participation::Combat
                    })
                    .map(|(ticket, _)| *ticket)
                    .collect();
                (Some(applied), recipients)
            }
        };
        self.auto_gun_last_hit.insert(window_key, now);
        let performance = crate::arena_messages::auto_gun_performance(
            attacker,
            hit_tank,
            hit_block_hash,
            is_shield,
        );
        for ticket in recipients {
            self.deliver(ticket, vec![performance.clone()])?;
        }
        let Some(hit) = hit else {
            return Ok(Vec::new());
        };
        let applied = self.room_hit_tick(room_id, hit.0, hit.1, hit.2)?;
        self.apply_arena_tick(room_id, Some(game.ticket), applied)
    }

    /// Game3030 `s_missile_fire`: the launcher reports its spawn pose. The
    /// ledger binds the missile's damage row from the launcher block the
    /// member really owns; nothing is settled here.
    fn game_missile_fire(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        use crate::arena::combat::EquipmentControl;
        let fire = crate::arena::combat::decode_missile_fire(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let owner = game.player.get() as u64;
        if room.has_spec_perm(owner, crate::combat_status::COMBAT_SPEC_INVISIBLE) {
            return Ok(Vec::new());
        }
        let guided = crate::arena::combat::missile_action::is_player_guided(fire.weapon_type);
        if guided
            && room.has_spec_perm(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN)
        {
            return Ok(Vec::new());
        }
        let member = room
            .members
            .get(&game.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        if !member.entered
            || member.participation != crate::arena::Participation::Combat
            || member.dismantled
        {
            return Ok(Vec::new());
        }
        let garage = crate::blueprints::garage_mode(member.plan.id);
        let launcher = member
            .plan
            .plan
            .iter()
            .find(|block| block.id == fire.weapon_id)
            .or_else(|| {
                member
                    .plan
                    .plan
                    .iter()
                    .find(|block| block.block_type == fire.weapon_type)
            });
        let Some(launcher) = launcher else {
            return Ok(Vec::new());
        };
        let Some(weapon) = self
            .config
            .combat
            .weapon(garage, launcher, EquipmentControl::Player)
        else {
            return Ok(Vec::new());
        };
        if weapon.config.weapon_component.as_deref() != Some("weapon_missile")
            || (fire.weapon_type != launcher.block_type && fire.weapon_type != weapon.weapon_type_id)
            || weapon.config.emitter_action_id().is_some_and(|action| {
                action.as_bytes() != fire.action_type.as_slice()
            })
        {
            return Ok(Vec::new());
        }
        let launch = crate::arena::volley::MissileLaunch {
                weapon: launcher.block_type,
                launcher: launcher.id,
                damage: weapon
                    .config
                    .damage
                    .unwrap_or(crate::arena::combat::DAMAGE_4020),
                pos: fire.absolute_pos,
                rot: fire.rot,
                action: fire.action_type.clone(),
                action_obj: fire.action_obj_str.clone(),
            };
        if crate::arena::combat::missile_action::is_player_guided(launcher.block_type) {
            if room.has_spec_perm(owner, crate::combat_status::COMBAT_SPEC_LOCK_BAN) {
                return Ok(Vec::new());
            }
            // Game3030 has no bullet id. Only the owner of a just-accepted
            // action may receive the server's id and create the native entity.
            if launcher.id != fire.weapon_id
                || !fire.absolute_pos.iter().chain(&fire.rot).all(|v| v.is_finite())
            {
                return Ok(Vec::new());
            }
            let Some(session) = crate::arena::combat::missile_action::reported_session(
                &fire.action_obj_str, owner, launcher, &weapon,
            ) else {
                return Ok(Vec::new());
            };
            let launcher_id = launcher.id;
            let bullet = crate::world::next_entity_guid();
            let create = crate::arena_messages::missile_fire(
                owner, bullet, launcher_id, weapon.weapon_type_id, &launch.action,
                fire.absolute_pos, fire.rot, &launch.action_obj,
            ).map_err(|_| IdentityError::Protocol)?;
            let Some(state) = room.members.get_mut(&game.ticket)
                .and_then(|member| member.skills.get_mut(&launcher_id))
            else {
                return Ok(Vec::new());
            };
            if !state.claim_missile_launch(session, bullet, launch, Instant::now()) {
                return Ok(Vec::new());
            }
            if room.match_type() == 1201 {
                room.pk_1201_combat_started = true;
            }
            return Ok(vec![encoded_response(create)]);
        }
        room.volleys.launch_missile(game.player.get() as u64, launch);
        if room.match_type() == 1201 {
            room.pk_1201_combat_started = true;
        }
        Ok(Vec::new())
    }

    /// Game3031 `s_missile_move`: the client's flight sample. It binds the
    /// bullet id to this owner's pending launch and keeps the newest pose. The
    /// first binding also announces Game1037 so every other client builds the
    /// missile entity instead of only seeing its damage later.
    fn game_missile_move(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mv = crate::arena::combat::decode_missile_move(payload)
            .map_err(|_| IdentityError::Protocol)?;
        if !mv.pos.iter().chain(&mv.rot).all(|value| value.is_finite()) {
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let Some(member) = room.members.get(&game.ticket) else {
            return Ok(Vec::new());
        };
        if !member.entered
            || member.participation != crate::arena::Participation::Combat
            || member.dismantled
        {
            return Ok(Vec::new());
        }
        let owner = game.player.get() as u64;
        if let Some(missiles) = self.aoi_missiles.get_mut(&room_id)
            && missiles.guided.contains(owner, mv.bullet_id)
        {
            if let Some(geometry) = room.geometry.clone() {
                match missiles
                    .guided
                    .advance(owner, mv.bullet_id, mv.pos, room, &geometry)
                {
                    Ok(GuidedMotion::Collision(_) | GuidedMotion::Stopped(_)) => {
                        return self.finish_room_missile(game, room_id, mv.bullet_id);
                    }
                    Ok(GuidedMotion::Flying(_)) => {}
                    Err(_) => return Ok(Vec::new()),
                }
            }
            room.volleys.track_missile(owner, mv.bullet_id, mv.pos, mv.rot);
            let update = if let Some(entry) = missiles.replay.get_mut(&mv.bullet_id) {
                let frame = entry.motion.as_mut().and_then(|motion| {
                    motion.advance(room.physics_epoch, Instant::now(), mv.bullet_id, mv.pos, mv.rot)
                });
                entry.pos = mv.pos;
                entry.rot = mv.rot;
                frame
            } else {
                None
            };
            if let Some(update) = update {
                let recipients: Vec<_> = room.members.iter()
                    .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect();
                for ticket in recipients {
                    self.deliver(ticket, vec![update.clone()])?;
                }
            }
            return Ok(Vec::new());
        }
        // A 4060 is held on its specific skill until the server-issued id
        // sends its first sample. The normal ledger then takes over without
        // treating Game3030's socket pose as a collision sample.
        let member = room.members.get_mut(&game.ticket).expect("checked member");
        for state in member.skills.values_mut() {
            match state.take_missile_first_move(mv.bullet_id, Instant::now()) {
                crate::arena::combat::missile_action::FirstMove::Missing => {}
                crate::arena::combat::missile_action::FirstMove::Expired => {
                    return Ok(vec![encoded_response(crate::arena_messages::missile_out_aoi(
                        mv.bullet_id, false,
                    ))]);
                }
                crate::arena::combat::missile_action::FirstMove::Ready(launch) => {
                    room.volleys.launch_missile(owner, launch);
                    break;
                }
            }
        }
        let Some(start) = room
            .volleys
            .track_missile(owner, mv.bullet_id, mv.pos, mv.rot)
        else {
            return Ok(Vec::new());
        };
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        let body = crate::arena_messages::missile_fire(
            start.owner,
            start.bullet_id,
            start.launch.launcher,
            start.launch.weapon,
            &start.launch.action,
            start.launch.pos,
            start.rot,
            &start.launch.action_obj,
        )
        .map_err(|_| IdentityError::Protocol)?;
        // The s4 capture pairs every 1038 `emit_4060` with a 377 for the same
        // bullet id: `weapon_id` is the launcher block GUID, `weapon_type` the
        // resolved skill, `skin_type` the launcher block's skin, `action_obj_str`
        // the Game3030 envelope verbatim, and `team_collision_id` the scene's
        // recovered team-collision slot (the same value Game207 hands to
        // `col_tank.set_team_collision_id`; s4 only ever carries 2048/2816).
        let skin_type = room.members.get(&game.ticket).map_or(0, |member| {
            crate::arena_skills::block_skin_type(&member.plan, start.launch.launcher)
        });
        let wire_weapon = if crate::arena::combat::missile_action::is_player_guided(start.launch.weapon) {
            crate::arena::combat::missile_action::reported_weapon_type(&start.launch.action_obj)
                .ok_or(IdentityError::Protocol)?
        } else {
            start.launch.weapon
        };
        let enter = crate::arena_messages::missile_enter_aoi(
            start.owner,
            start.bullet_id,
            start.launch.launcher,
            wire_weapon,
            &start.launch.action_obj,
            start.launch.pos,
            start.rot,
            skin_type,
            self.config.arena_collision_id,
        )
        .map_err(|_| IdentityError::Protocol)?;
        let (motion, initial_pose) = if crate::arena::combat::missile_action::is_player_guided(start.launch.weapon) {
            let (motion, initial) = identity_guided_missile_motion::MissileMotion::first(
                room.physics_epoch, Instant::now(), mv.bullet_id, mv.pos, mv.rot,
            );
            (Some(motion), Some(initial))
        } else {
            (None, None)
        };
        let missiles = self.aoi_missiles.entry(room_id).or_default();
        missiles.guided.bind(owner, mv.bullet_id, mv.pos)
            .map_err(|_| IdentityError::Protocol)?;
        if missiles.replay.len() >= AOI_RETAINED_MISSILES
            && let Some((bullet, evicted)) = missiles.replay.pop_first()
        {
            missiles.guided.finish(evicted.owner, bullet);
            room.volleys.explode_missile(evicted.owner, bullet);
        }
        missiles.replay.insert(
            start.bullet_id,
            AoiMissile {
                owner: start.owner,
                bullet_id: start.bullet_id,
                weapon: start.launch.weapon,
                launcher: start.launch.launcher,
                pos: start.launch.pos,
                rot: start.rot,
                action: start.launch.action.clone(),
                action_obj: start.launch.action_obj.clone(),
                motion,
            },
        );
        for ticket in recipients {
            let frames = if crate::arena::combat::missile_action::is_player_guided(start.launch.weapon) {
                vec![enter.clone(), initial_pose.clone().expect("4060 initial pose")]
            } else {
                vec![body.clone(), enter.clone()]
            };
            self.deliver(ticket, frames)?;
        }
        Ok(Vec::new())
    }

    /// Game3032 names an ending missile. Damage requires a contact already
    /// corroborated by the room geometry and the reported flight segment.
    fn game_missile_explode(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let bullet_id = crate::arena::combat::decode_missile_explode(payload)
            .map_err(|_| IdentityError::Protocol)?;
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if game.leaving_arena {
            return Ok(Vec::new());
        }
        self.finish_room_missile(game, room_id, bullet_id)
    }

    fn finish_room_missile(
        &mut self,
        game: &GameSession,
        room_id: crate::arena::RoomId,
        bullet_id: u64,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let owner = game.player.get() as u64;
        if let Some(room) = self.rooms.get_mut(room_id)
            && let Some(member) = room.members.get_mut(&game.ticket)
            && member.skills.values_mut().any(|state| state.cancel_pending_missile(bullet_id))
        {
            return Ok(vec![encoded_response(crate::arena_messages::missile_out_aoi(
                bullet_id, false,
            ))]);
        }
        let Some(missiles) = self.aoi_missiles.get_mut(&room_id) else {
            return Ok(Vec::new());
        };
        let Some(end) = missiles.guided.finish(owner, bullet_id) else {
            return Ok(Vec::new());
        };
        let skill_type = match missiles.replay.remove(&bullet_id) {
            Some(missile) if crate::arena::combat::missile_action::is_player_guided(missile.weapon) => {
                Some(crate::arena::combat::missile_action::reported_weapon_type(&missile.action_obj)
                    .ok_or(IdentityError::Protocol)?)
            }
            _ => None,
        };
        if missiles.replay.is_empty() {
            self.aoi_missiles.remove(&room_id);
        }

        let now = unix_millis()? as f64 / 1000.0;
        let mut tick = crate::arena_infinite::ArenaTick::default();
        let damage_window = self.mode_matches.get(&room_id).is_none_or(|mode| {
            !mode.is_ended() && !mode.is_preparing_capture()
        });
        let (outcomes, weapon, confirmed, observers) = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let blast = room.volleys.explode_missile(owner, bullet_id);
            let weapon = blast.as_ref().map_or(0, |blast| blast.weapon);
            let match_ended = room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Ended);
            let actor_active = room.members.get(&game.ticket).is_some_and(|member| {
                member.entered && member.participation == crate::arena::Participation::Combat
                    && !member.dismantled
            });
            let rules_running = room
                .infinite
                .as_ref()
                .is_some_and(|rules| rules.phase() == crate::arena_infinite::ArenaPhase::Running);
            let confirmed = blast.is_some() && matches!(end, GuidedEnd::Collision(_));
            let outcomes = if let (Some(mut blast), GuidedEnd::Collision(hit), Some(geometry)) =
                (blast, end, room.geometry.clone())
                && damage_window && !match_ended && actor_active
            {
                // Damage action lookup uses the skill row, while the room's
                // ownership and scoring continue to use the equipped block.
                if let Some(skill_type) = skill_type {
                    blast.weapon = skill_type;
                }
                identity_guided_missile::resolve_guided_blast(
                    room, &blast, hit, &geometry, &self.config.combat, !rules_running,
                )
            } else {
                Vec::new()
            };
            let observers = room.members.iter()
                .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                .map(|(ticket, _)| *ticket)
                .collect::<Vec<_>>();
            (outcomes, weapon, confirmed, observers)
        };
        for outcome in outcomes {
            let partial = self.room_hit_tick(
                room_id,
                outcome,
                crate::arena_infinite::DamageSource::shot_by(owner, weapon),
                now,
            )?;
            tick.frames.extend(partial.frames);
            tick.revivals.extend(partial.revivals);
            tick.ended |= partial.ended;
        }
        let removal = crate::arena_messages::missile_out_aoi(bullet_id, confirmed);
        for ticket in observers {
            self.deliver(ticket, vec![removal.clone()])?;
        }
        let mut owner_frames = if crate::arena::combat::missile_action::is_player_guided(weapon) {
            vec![encoded_response(removal)]
        } else {
            Vec::new()
        };
        if !tick.frames.is_empty() || !tick.revivals.is_empty() {
            owner_frames.extend(self.apply_arena_tick(room_id, Some(game.ticket), tick)?);
        }
        Ok(owner_frames)
    }

    fn gameplay_message(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.leaving_arena {
            if matches!(message_id, 3007 | 5452 | 2000 | 5131) {
                return Self::validate_arena_telemetry(message_id, payload);
            }
            crate::client_gameplay::decode(message_id, payload)
                .map_err(|_| IdentityError::Protocol)?;
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena.filter(|_| game.arena.is_some()) else {
            return self.game_trial_message(game, message_id, payload);
        };
        if matches!(message_id, crate::client_gameplay::MSG_INPUT_SYNC | crate::client_gameplay::MSG_SYNC_CLIENT_PHYSICS)
            && self.remote_bombs.busy(room_id, game.player.get() as u64)
        {
            let mut remote_bombs = std::mem::take(&mut self.remote_bombs);
            let routed = self.route_remote_bomb_gameplay(
                &mut remote_bombs, game, message_id, payload, Instant::now(),
            );
            self.remote_bombs = remote_bombs;
            if let Some(dispatch) = routed? {
                return Ok(dispatch.frames);
            }
        }
        let dead_capture_member = self
            .rooms
            .get(room_id)
            .is_some_and(|room| matches!(room.match_type(), 600 | 602 | 603 | 604))
            && self
                .mode_matches
                .get(&room_id)
                .and_then(|mode| mode.participant_alive(game.player.get() as u64))
                == Some(false);
        let social_lobby = self.is_social_lobby(game);
        let trace_native_physics = self.native_physics_qa.is_some_and(|qa| qa.player == game.player);
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let member = room
            .members
            .get_mut(&game.ticket)
            .ok_or(IdentityError::WrongPhase)?;
        if !member.entered {
            return Err(IdentityError::WrongPhase);
        }
        if matches!(message_id, 3007 | 5452 | 2000 | 5131) {
            return Self::validate_arena_telemetry(message_id, payload);
        }
        let action = crate::client_gameplay::decode(message_id, payload)
            .map_err(|_| IdentityError::Protocol)?;
        if room
            .infinite
            .as_ref()
            .and_then(|rules| rules.competitor(game.player.get() as u64))
            .is_some_and(|entry| !entry.alive)
            && matches!(message_id, 1025 | 1028)
        {
            return Ok(Vec::new());
        }
        if dead_capture_member && matches!(message_id, 1025 | 1028) {
            return Ok(Vec::new());
        }
        // A dismantled member has no tank to move, so its pose stream neither
        // updates the room snapshot nor reaches the other players.
        if member.dismantled && matches!(message_id, 1025 | 1028) {
            return Ok(Vec::new());
        }
        if matches!(
            member.participation,
            crate::arena::Participation::Observing(_)
        ) && matches!(message_id, 1025 | 1028)
        {
            return Ok(Vec::new());
        }
        if member.participation == crate::arena::Participation::Choosing && message_id == 1025 {
            return Ok(Vec::new());
        }
        let mut broadcast = None;
        let mut pending_physics = None;
        match action {
            crate::client_gameplay::Action::ClientPhysics(snapshot) => {
                if !snapshot
                    .pos
                    .iter()
                    .chain(snapshot.rotation.iter())
                    .chain(snapshot.velocity.iter())
                    .chain(snapshot.angular_velocity.iter())
                    .all(|value| value.is_finite())
                {
                    return Err(IdentityError::Protocol);
                }
                if social_lobby && !member.travel.accept(member.snapshot.pos, snapshot.pos, Instant::now()) {
                    return Err(IdentityError::Protocol);
                }
                if trace_native_physics {
                    identity_native_physics_qa::pose(&snapshot);
                }
                pending_physics = Some(identity_passive_melee::PendingPhysics {
                    before: member.snapshot,
                    after: snapshot,
                });
                let mut beacons = member.health.values().filter(|block| {
                    block.block_type == crate::identity_space_beacon::BLOCK_TYPE && block.hp > 0
                }).peekable();
                if beacons.peek().is_some() {
                    let at = Instant::now();
                    let wall_seconds = unix_millis()? as f64 / 1000.0;
                    for block in beacons {
                        member.beacon.record(block.block_guid, snapshot.frame_cnt, snapshot.pos, at, wall_seconds);
                    }
                }
                member.snapshot = snapshot;
            }
            crate::client_gameplay::Action::InputSync(input) => {
                if input.target_guid != game.player.get() as u64 {
                    return Err(IdentityError::Protocol);
                }
                // Native input_cache.jump_input stores each grounded block's
                // grid hash in 1025, despite the IDL field's `block_ids` name.
                // Retain the previous GUID form only for an equipped jump block.
                let mut hashes = Vec::with_capacity(input.jump_block_ids.len());
                if !input.jump_block_ids.is_empty() {
                    let garage = crate::blueprints::garage_mode(member.plan.id);
                    let jump_blocks: Vec<_> = member
                        .plan
                        .plan
                        .iter()
                        .filter_map(|block| {
                            let weapon = self.config.combat.weapon(
                                garage,
                                block,
                                crate::arena::combat::EquipmentControl::Player,
                            )?;
                            if weapon.config.component() != Some("skill_jump") {
                                return None;
                            }
                            let position = <[i16; 3]>::try_from(block.position.as_slice()).ok()?;
                            Some((block.id, crate::arena::combat::grid_position_key(position)))
                        })
                        .collect();
                    for value in &input.jump_block_ids {
                        let hash = jump_blocks
                            .iter()
                            .find(|(_, hash)| u64::from(*hash) == *value)
                            .or_else(|| jump_blocks.iter().find(|(guid, _)| guid == value))
                            .map(|(_, hash)| *hash)
                            .ok_or(IdentityError::Protocol)?;
                        hashes.push(hash);
                    }
                }
                if trace_native_physics {
                    identity_native_physics_qa::control(&input);
                }
                if input.use_all_leg != 0 || !input.jump_block_ids.is_empty() {
                    if input.use_all_leg != 0 {
                        hashes.clear();
                    }
                    broadcast = Some(crate::arena_messages::player_jump(
                        game.player.get() as u64,
                        input.use_all_leg,
                        &hashes,
                    ));
                }
            }
            crate::client_gameplay::Action::ToggleClientSimulate(reply) => {
                if trace_native_physics {
                    identity_native_physics_qa::wheel_reply(member, &reply);
                }
            }
            crate::client_gameplay::Action::StateSync(sync) => {
                broadcast = identity_arena_control::aim_state_frame(
                    game.player.get() as u64,
                    &sync,
                    payload,
                )?;
            }
        }
        if let Some(body) = broadcast {
            let recipients: Vec<_> = room
                .members
                .iter()
                .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                .map(|(ticket, _)| *ticket)
                .collect();
            for ticket in recipients {
                self.deliver(ticket, vec![body.clone()])?;
            }
        }
        if let Some(movement) = pending_physics {
            self.pending_physics
                .entry(room_id)
                .or_default()
                .entry(game.ticket)
                .and_modify(|pending| pending.after = movement.after)
                .or_insert(movement);
        }
        Ok(Vec::new())
    }

    fn validate_arena_telemetry(
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let valid = match message_id {
            3007 => payload.len() == 1,
            5452 => payload.is_empty(),
            2000 => payload.len() == 6,
            5131 => payload.len() == 8,
            _ => false,
        };
        if valid {
            Ok(Vec::new())
        } else {
            Err(IdentityError::Protocol)
        }
    }

    fn game_arena_combat(
        &mut self,
        game: &GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if message_id == 3041 {
            self.record_skill_extra(game, payload);
        }
        // Native physics emits combat bodies for every jump leg of a shared
        // button, in bursts, and reorders skill/force pairs around teleports.
        // One unparsable or unmatched body is client noise, not a transport
        // failure: failing here dropped the whole game socket.
        let request = match crate::arena::combat::decode_request(message_id, payload) {
            Ok(request) => request,
            Err(error) => {
                eprintln!(
                    "combat request ignored messageId={message_id} payloadLen={} error={error}",
                    payload.len()
                );
                return Ok(Vec::new());
            }
        };
        if game.leaving_arena {
            if let Some(retired) = game.retired_combat.as_ref()
                && let Err(error) = retired.accept(request)
            {
                eprintln!("retired combat request ignored messageId={message_id} error={error}");
            }
            return Ok(Vec::new());
        }
        let Some(room_id) = game.arena else {
            return Ok(Vec::new());
        };
        if self.native_physics_qa.is_some_and(|qa| qa.player == game.player)
            && let crate::arena::combat::CombatRequest::ForceReply { force_id, frame_cnt, is_begin } = &request
        {
            identity_native_physics_qa::force_reply(*force_id, *frame_cnt, *is_begin);
        }
        let held_weapon_allowed = message_id != 3041 || self.held_weapons_allowed(room_id);
        let sessions = &self.game_sessions;
        let mode = self.mode_matches.get(&room_id);
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let Some(member) = room.members.get(&game.ticket) else {
            return Ok(Vec::new());
        };
        if member.participation != crate::arena::Participation::Combat
            || member.dismantled
            || room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(game.player.get() as u64))
                .is_some_and(|entry| !entry.alive)
        {
            return Ok(Vec::new());
        }
        let control_block = match &request {
            crate::arena::combat::CombatRequest::Skill { block_guid, .. }
            | crate::arena::combat::CombatRequest::Cancel { block_guid } => member
                .plan
                .plan
                .iter()
                .find(|block| block.id == *block_guid)
                .map(|block| (block.id, block.block_type)),
            _ => None,
        };
        let weapon_state = match &request {
            crate::arena::combat::CombatRequest::WeaponState { block_guid, state }
                if member.plan.plan.iter().any(|block| {
                    block.id == *block_guid && block.block_type == identity_piercing_ray_3104010::WEAPON_TYPE
                }) => Some((*block_guid, *state)),
            _ => None,
        };
        let prepared_nightingale = if let crate::arena::combat::CombatRequest::Skill { .. } = &request
            && let Some((block, identity_nightingale_1011::BLOCK_TYPE)) = control_block
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            match identity_nightingale_1011::prepare(room, &self.config.combat, game.ticket, block) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    eprintln!("nightingale request rejected in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_smoke = if let crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } = &request
            && let Some((block, identity_smoke_11030::BLOCK_TYPE | 11031 | 11032)) = control_block
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            match identity_smoke_11030::prepare(room, &self.config.combat, game.ticket, block, extra_kwargs) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    eprintln!("smoke request rejected in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_piercing = match &request {
            crate::arena::combat::CombatRequest::Skill { block_guid, .. }
                if control_block.is_some_and(|(_, kind)| kind == identity_piercing_ray_3104010::WEAPON_TYPE) =>
            {
                if !held_weapon_allowed {
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(*block_guid))]);
                }
                match room.piercing_rays.prepare(
                    room, &self.config.combat, game.ticket, &request, Instant::now(),
                ) {
                    Ok(prepared) => Some(prepared),
                    Err(error) => {
                        eprintln!("piercing ray request rejected in room {room_id}: {error:?}");
                        return Ok(vec![encoded_response(crate::arena_messages::skill_fail(*block_guid))]);
                    }
                }
            }
            _ => None,
        };
        let prepared_beacon = if let crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } = &request
            && let Some((block, crate::identity_space_beacon::BLOCK_TYPE)) = control_block
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            match crate::identity_space_beacon::prepare(&self.config.combat, member, block, extra_kwargs, Instant::now()) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    eprintln!("space beacon request rejected in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_detector = if let crate::arena::combat::CombatRequest::Skill { .. } = &request
            && let Some((block_guid, crate::identity_detector_flight::WEAPON_TYPE)) = control_block
            && let Some(block) = member.plan.plan.iter().find(|block| block.id == block_guid)
            && let Some(weapon) = self.config.combat.weapon(
                crate::blueprints::garage_mode(member.plan.id),
                block,
                crate::arena::combat::EquipmentControl::Player,
            )
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_guid))]);
            }
            let owner = game.player.get() as u64;
            let team = u32::from(room.combat_teams.get(&owner).copied().unwrap_or(0));
            match crate::identity_detector_flight::prepare(
                &self.config.combat, member, block, &weapon, &request, team, Instant::now(),
            ) {
                Ok((projectile, frames)) => Some((block_guid, projectile, frames)),
                Err(error) => {
                    eprintln!("detector launch refused in room {room_id}: {error}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_guid))]);
                }
            }
        } else {
            None
        };
        let prepared_phantom = if message_id == 3041 && held_weapon_allowed
            && let Some((block, identity_phantom_decoy::BLOCK_TYPE)) = control_block
        {
            match identity_phantom_decoy::RoomPhantomDecoys::prepare(
                room, game.ticket, block, &self.config.combat, self.config.arena_collision_id, Instant::now(),
            ) {
                Ok(prepared) => Some((block, prepared)),
                Err(error) => {
                    eprintln!("phantom decoy unavailable in room {room_id}: {error:?}");
                    None
                }
            }
        } else {
            None
        };
        let prepared_data_storage = if let crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } = &request
            && let Some((block, identity_data_storage_phase::BLOCK_TYPE)) = control_block
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            let prepared = identity_data_storage_phase::prepare(
                room, &self.config.combat, mode, game.ticket, block, extra_kwargs,
                Instant::now(), unix_millis()? as f64 / 1000.0,
                |ticket| ticket == game.ticket || identity_gravity_gun::session_can_control(
                    sessions.get(&ticket).and_then(Option::as_ref), room_id,
                ),
            );
            match prepared {
                Ok(identity_data_storage_phase::PreparedPhase::Pickup) => None,
                Ok(identity_data_storage_phase::PreparedPhase::Delivery(delivery)) => Some((block, delivery)),
                Err(reject) => {
                    eprintln!("repair storage request rejected in room {room_id}: {reject:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_aero = if message_id == 3041
            && let Some((block, kind)) = control_block
            && crate::identity_aero_toggle::manages(kind)
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            match room.aero_toggles.prepare(room, &self.config.combat, game.ticket, block, Instant::now()) {
                Ok(prepared) => prepared,
                Err(reject) => {
                    eprintln!("aircraft phase request rejected in room {room_id}: {reject:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let gravity_block = control_block.filter(|(_, kind)| *kind == 3_211_010).map(|(id, _)| id);
        let magnet_block = control_block.filter(|(_, kind)| *kind == 3_411_020).map(|(id, _)| id);
        let emp_block = control_block
            .filter(|(_, kind)| matches!(*kind, 4_110 | 4_111 | 4_112 | 1_004_110 | 1_004_111))
            .map(|(id, _)| id);
        if !held_weapon_allowed
            && let Some((block, _)) = control_block.filter(|(_, kind)| {
                crate::arena::combat::bomb_plane::is_plane_block(*kind)
            })
        {
            return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
        }
        if let Some(block) = gravity_block {
            let active = room.gravity_guns.contains(game.ticket, block);
            if message_id == 3041 && (!held_weapon_allowed || active) {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                    block,
                ))]);
            }
            // The native client can follow Game1041 with a generic cancel.
            // Do not restart an already running release cooldown in that case.
            if message_id == 1036 && !active {
                return Ok(Vec::new());
            }
        }
        let prepared_remote = if let crate::arena::combat::CombatRequest::Skill { block_guid, .. } = &request
            && let Some(block) = member.plan.plan.iter().find(|block| block.id == *block_guid)
            && let Some(weapon) = self.config.combat.weapon(
                crate::blueprints::garage_mode(member.plan.id), block, crate::arena::combat::EquipmentControl::Player,
            )
            && crate::arena_remote_bomb::manages(weapon.weapon_type_id)
        {
            let owner = game.player.get() as u64;
            if !held_weapon_allowed || self.remote_bombs.busy(room_id, owner) {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(*block_guid))]);
            }
            let team = u32::from(room.combat_teams.get(&owner).copied().unwrap_or(0));
            match crate::arena_remote_bomb::prepare(
                room.scene_id(), &self.config.combat, member, block, &weapon, &request, team, Instant::now(),
            ) {
                Ok((flight, frames)) => Some((*block_guid, flight, frames)),
                Err(error) => {
                    eprintln!("remote bomb launch refused in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(*block_guid))]);
                }
            }
        } else {
            None
        };
        let prepared_cluster = if let crate::arena::combat::CombatRequest::Skill { .. } = &request
            && let Some((block_id, block_type)) = control_block
            && let Some(block) = member.plan.plan.iter().find(|block| block.id == block_id)
            && let Some(weapon) = self.config.combat.weapon(
                crate::blueprints::garage_mode(member.plan.id), block,
                crate::arena::combat::EquipmentControl::Player,
            )
            && identity_cluster_tracker::manages(block_type, weapon.weapon_type_id)
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_id))]);
            }
            let Some(phase_duration) = weapon.config.persist_time
                .and_then(|seconds| Duration::try_from_secs_f32(seconds).ok())
            else {
                eprintln!("cluster skill {} has no valid action duration", weapon.weapon_type_id);
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_id))]);
            };
            let uses_energy = block_type == crate::arena_cluster_tracker::SHOWROOM_TYPE
                || identity_cluster_tracker::is_mode_variant(block_type, weapon.weapon_type_id);
            let use_copy_energy = identity_cluster_tracker::is_mode_variant(block_type, weapon.weapon_type_id)
                && room.copy_tanks.is_active(game.ticket);
            let energy_ready = if use_copy_energy {
                room.copy_tanks.active_ultimate_ready(game.ticket)
            } else {
                room.cluster_showroom_energy.ready(game.ticket, block_id)
            };
            if uses_energy && !energy_ready
            {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_id))]);
            }
            if block_type == crate::arena_cluster_tracker::SHOWROOM_TYPE
                && self.native_physics_qa.is_some_and(|qa| qa.player == game.player)
                && let crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } = &request
            {
                identity_native_physics_qa::showroom_barrel(member, block, extra_kwargs);
            }
            identity_magnet::refresh_fixed_combat_teams(room, mode);
            match identity_cluster_tracker::prepare(
                room, &self.config.combat, game.ticket, &request, &self.arena_geometry,
                self.skill_placements.get(&room_id), Instant::now(), |ticket| {
                    ticket == game.ticket || identity_gravity_gun::session_can_control(
                        sessions.get(&ticket).and_then(Option::as_ref), room_id,
                    )
                },
            ) {
                Ok(launches) => Some((block_id, launches, uses_energy, use_copy_energy, phase_duration)),
                Err(error) => {
                    eprintln!("cluster launch refused in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block_id))]);
                }
            }
        } else {
            None
        };
        let prepared_copy = if let crate::arena::combat::CombatRequest::Skill { .. } = &request
            && let Some((block, kind)) = control_block
            && crate::arena_copy_tank::is_copy_block(kind)
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            let mut copies = std::mem::take(&mut room.copy_tanks);
            let prepared = copies.prepare(
                room, &self.config.combat, game.ticket, &request, &self.arena_geometry,
                self.skill_placements.get(&room_id), Instant::now(), |ticket| {
                    ticket == game.ticket || identity_gravity_gun::session_can_control(
                        sessions.get(&ticket).and_then(Option::as_ref), room_id,
                    )
                },
            );
            room.copy_tanks = copies;
            match prepared {
                Ok(prepared) => Some((block, prepared)),
                Err(error) => {
                    eprintln!("vehicle copy refused in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_guide = if let crate::arena::combat::CombatRequest::Skill { block_guid, .. } = &request
            && let Some((block, kind)) = control_block
            && identity_guide_3604010::manages(kind, kind)
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            identity_magnet::refresh_fixed_combat_teams(room, mode);
            match identity_guide_3604010::prepare(
                room, &self.config.combat, game.ticket, &request, &self.arena_geometry,
                self.skill_placements.get(&room_id), Instant::now(), |ticket| {
                    ticket == game.ticket
                        || identity_gravity_gun::session_can_control(
                            sessions.get(&ticket).and_then(Option::as_ref), room_id,
                        )
                },
            ) {
                Ok((projectile, frames)) => Some((block, projectile, frames)),
                Err(error) => {
                    eprintln!("guide missile launch refused in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(*block_guid))]);
                }
            }
        } else {
            None
        };
        let prepared_bombardment = if let crate::arena::combat::CombatRequest::Skill { .. } = &request
            && let Some((block, kind)) = control_block
            && identity_bombardment::manages(kind, kind)
        {
            if !held_weapon_allowed {
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            match identity_bombardment::prepare(
                room, &self.config.combat, game.ticket, &request, &self.arena_geometry,
                self.skill_placements.get(&room_id), Instant::now(),
            ) {
                Ok(prepared) => Some((block, prepared)),
                Err(error) => {
                    eprintln!("bombardment refused in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            None
        };
        let prepared_magnet = match (magnet_block, &request) {
            (Some(block), crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. }) => {
                let prepared = held_weapon_allowed.then(|| {
                    identity_magnet::refresh_fixed_combat_teams(room, mode);
                    room.magnets.prepare(
                        room,
                        self.skill_placements.get(&room_id),
                        &self.config.combat,
                        game.ticket,
                        block,
                        extra_kwargs,
                        |ticket| {
                            ticket == game.ticket
                                || identity_gravity_gun::session_can_control(
                                    sessions.get(&ticket).and_then(Option::as_ref),
                                    room_id,
                                )
                        },
                    )
                });
                match prepared {
                    Some(Ok(link)) => Some(link),
                    _ => {
                        return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                            block,
                        ))]);
                    }
                }
            }
            (Some(block), crate::arena::combat::CombatRequest::Cancel { .. })
                if !room.magnets.contains(game.ticket, block) =>
            {
                return Ok(Vec::new());
            }
            _ => None,
        };
        // Skills the private catalog cannot resolve (legs such as the
        // Skywalker block carry no `weapon_id`, cosmetics, unknown equipment)
        // must not tear the game connection down: the native client fires them
        // from the HUD and would otherwise look like a random disconnect.
        if self.native_physics_qa.is_some_and(|qa| qa.player == game.player)
            && let Some((block_id, weapon)) = control_block
            && identity_stage_gatling::owns(game, weapon)
            && let Some(npc) = game.trial.as_ref().and_then(|trial| trial.first_stage_npc())
            && let crate::arena::combat::CombatRequest::Skill { extra_kwargs, .. } = &request
            && let Some(member) = room.members.get(&game.ticket)
            && let Some(block) = member.plan.plan.iter().find(|block| block.id == block_id)
        {
            identity_native_physics_qa::stage_gatling_aim(room, member, block, extra_kwargs, npc);
        }
        let buff_request = matches!(message_id, 1036 | 3041).then(|| request.clone());
        let Ok(mut result) =
            crate::arena::combat::handle_request(room, game.ticket, &self.config.combat, request)
        else {
            eprintln!("combat request ignored messageId={message_id} rejected by combat rules");
            return Ok(Vec::new());
        };
        if room.match_type() == 1201
            && message_id == 3041
            && control_block.is_some_and(|(block, _)| frames_contain_block(&result.owner, 1047, block))
        {
            // Admission of any actual skill conservatively closes selection.
            room.pk_1201_combat_started = true;
        }
        if let Some((block, state)) = weapon_state {
            let mut aims = std::mem::take(&mut room.piercing_rays);
            aims.observe_state(room, &self.config.combat, game.ticket, block, state, Instant::now());
            room.piercing_rays = aims;
        }
        if let Some(crate::arena::combat::CombatRequest::Cancel { block_guid }) = &buff_request {
            room.piercing_rays.clear_block(game.ticket, *block_guid);
        }
        if let Some(prepared) = prepared_piercing {
            let mut aims = std::mem::take(&mut room.piercing_rays);
            if let Err(error) = aims.commit(room, &self.config.combat, prepared, &mut result) {
                eprintln!("piercing ray settlement failed in room {room_id}: {error:?}");
            }
            room.piercing_rays = aims;
        }
        let mut storage_delivered = false;
        if let Some(prepared) = prepared_aero
            && frames_contain_block(&result.owner, 1047, prepared.block_guid)
        {
            let block = prepared.block_guid;
            let owner = prepared.owner_guid;
            let seconds = prepared.cooldown_seconds;
            let state = match room.aero_toggles.commit(prepared) {
                Ok(state) => state,
                Err(reject) => {
                    eprintln!("aircraft phase commit failed in room {room_id}: {reject:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            };
            result.owner.push(state.clone());
            result.observers.push(state);
            if !frames_contain_block(&result.owner, 1044, block) {
                result.owner.push(crate::arena_messages::skill_cd_start(block, seconds));
            }
            if !frames_contain_block(&result.owner, 352, block) {
                result.owner.push(combat_block_frame(352, block));
            }
            if !frames_contain_block(&result.observers, 367, block) {
                result.observers.push(combat_block_frame(367, block));
            }
            self.weapon_cd_gate.insert((room_id, owner, block), true);
        }
        if let Some((block, delivery)) = prepared_data_storage
            && frames_contain_block(&result.owner, 1047, block)
        {
            let frames = match identity_data_storage_phase::commit(
                room, delivery, Instant::now(), unix_millis()? as f64 / 1000.0,
            ) {
                Ok(frames) => frames,
                Err(reject) => {
                    eprintln!("repair storage delivery failed in room {room_id}: {reject:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            };
            result.owner.extend(frames.owner_only);
            result.owner.extend(frames.room.iter().cloned());
            result.observers.extend(frames.room);
            self.weapon_cd_gate.insert((room_id, game.player.get() as u64, block), true);
            storage_delivered = true;
        }
        if let Some((block, projectile, frames)) = prepared_detector
            && frames_contain_block(&result.owner, 1047, block)
        {
            room.detector_flights.push(projectile);
            result.owner.extend(frames.iter().cloned());
            result.observers.extend(frames);
        }
        if let Some(prepared) = prepared_beacon
            && frames_contain_block(&result.owner, 1047, prepared.block_guid)
            && let Some(member) = room.members.get_mut(&game.ticket)
        {
            let guid = member.player.id.get() as u64;
            member.snapshot.pos = prepared.target_pos;
            member.snapshot.velocity = [0.0; 3];
            member.snapshot.angular_velocity = [0.0; 3];
            member.snapshot.grounded = 0;
            member.snapshot.in_contact = 0;
            member.beacon.clear();
            if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                pending.remove(&game.ticket);
            }
            let mut frames = Vec::from(prepared.frames);
            frames.push(crate::arena_messages::update_pos(guid, prepared.target_pos, member.snapshot.rotation));
            frames.push(crate::arena_messages::encode_space_beacon_state(
                guid,
                prepared.sample_wall_seconds as f32,
                (unix_millis()? as f64 / 1000.0) as f32,
            ));
            result.owner.extend(frames.iter().cloned());
            result.observers.extend(frames);
        }
        if let Some((block, prepared)) = prepared_bombardment
            && let Err(error) = self.bombardments.commit(room_id, prepared, &mut result)
        {
            eprintln!("bombardment registration failed in room {room_id}: {error:?}");
            return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
        }
        if let Some((block, flight, frames)) = prepared_remote
            && frames_contain_block(&result.owner, 1047, block)
        {
            if let Err(error) = self.remote_bombs.register(room_id, room.scene_id(), flight) {
                eprintln!("remote bomb registration failed in room {room_id}: {error:?}");
                return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
            }
            result.owner.extend(frames.iter().cloned());
            result.observers.extend(frames);
        }
        if let Some((block, projectile, frames)) = prepared_guide
            && frames_contain_block(&result.owner, 1047, block)
        {
            room.guide_projectiles.push(projectile);
            result.owner.extend(frames.iter().cloned());
            result.observers.extend(frames);
        }
        if let Some((block, weapon)) = control_block
            && room.match_type() == 800
            && identity_stage_gatling::owns(game, weapon)
            && game.trial.as_ref().is_some_and(|trial| trial.first_stage_task_is(60))
            && message_id == 3041
            && frames_contain_block(&result.owner, 1047, block)
            && room.stage_gatling.is_none()
        {
            room.stage_gatling = Some(identity_stage_gatling::Burst::new(
                game.ticket,
                block,
                Instant::now(),
            ));
        }
        if let Some((block, launches, uses_energy, use_copy_energy, phase_duration)) = prepared_cluster
            && frames_contain_block(&result.owner, 1047, block)
        {
            if uses_energy {
                let (owner, blocks) = if use_copy_energy {
                    let owner = room.copy_tanks.consume_active_ultimate(game.ticket)
                        .ok_or(IdentityError::Protocol)?;
                    let member = room.members.get(&game.ticket).ok_or(IdentityError::Protocol)?;
                    (owner, Self::ult_button_blocks(member, &self.config.combat, room.match_type()))
                } else {
                    room.cluster_showroom_energy.consume(game.ticket, block)
                        .ok_or(IdentityError::Protocol)?
                };
                result
                    .owner
                    .push(identity_cluster_tracker::showroom_energy_frame(owner, 0.0));
                let ready = crate::arena_messages::skill_ult_ready_state_sync(owner, &blocks, 0);
                result.owner.push(ready.clone());
                result.observers.push(ready);
                self.ult_ready_gate.insert((room_id, owner), false);
            }
            let now = Instant::now();
            let state = room.members.get_mut(&game.ticket)
                .and_then(|member| member.skills.get_mut(&block))
                .ok_or(IdentityError::Protocol)?;
            // The client action ends separately from projectile flight and cooldown.
            state.start_timed_skill_phase(now + phase_duration);
            for launch in launches {
                let (projectile, frames) = launch.commit(now);
                room.cluster_projectiles.push(projectile);
                result.owner.extend(frames.iter().cloned());
                result.observers.extend(frames);
            }
        }
        if let Some(prepared) = prepared_nightingale.as_ref()
            && frames_contain_block(&result.owner, 1047, prepared.block_guid)
        {
            let state = room.members.get_mut(&game.ticket)
                .and_then(|member| member.skills.get_mut(&prepared.block_guid))
                .ok_or(IdentityError::Protocol)?;
            // Private phase timing, not a recorded 1011 Game352 timestamp.
            state.start_timed_skill_phase(Instant::now() + prepared.phase_duration);
        }
        let mut copy_gravity = Vec::new();
        let mut vehicle_copied = false;
        let copy_deliveries = if let Some((block, prepared)) = prepared_copy
            && frames_contain_block(&result.owner, 1047, block)
        {
            let mut copies = std::mem::take(&mut room.copy_tanks);
            let frames = copies.commit(room, &self.config.combat, prepared, Instant::now());
            copy_gravity = copies.take_gravity_outputs();
            room.copy_tanks = copies;
            match frames {
                Ok(frames) => {
                    vehicle_copied = true;
                    if matches!(room.match_type(), 1200..=1202) {
                        room.cluster_showroom_energy.discard(game.ticket);
                    }
                    if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                        pending.remove(&game.ticket);
                    }
                    let (own, participants) = Self::split_arena_frames(room, frames, Some(game.ticket));
                    result.owner.extend(own);
                    participants
                }
                Err(error) => {
                    eprintln!("vehicle copy could not start in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(block))]);
                }
            }
        } else {
            Vec::new()
        };
        if let Some(crate::arena::combat::CombatRequest::Skill { block_guid, .. }) =
            buff_request.as_ref()
            && frames_contain_block(&result.owner, 1047, *block_guid)
        {
            if gravity_block == Some(*block_guid) {
                let mut guns = std::mem::take(&mut room.gravity_guns);
                let started = guns.begin(
                    room,
                    &self.config.combat,
                    game.ticket,
                    *block_guid,
                    Instant::now(),
                );
                room.gravity_guns = guns;
                if let Err(error) = started {
                    eprintln!("gravity gun rejected in room {room_id}: {error:?}");
                    return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                        *block_guid,
                    ))]);
                }
            } else if let Some(link) = prepared_magnet {
                let output = match room.magnets.commit(link, Instant::now()) {
                    Ok(output) => output,
                    Err(error) => {
                        eprintln!("magnet link rejected in room {room_id}: {error:?}");
                        return Ok(vec![encoded_response(crate::arena_messages::skill_fail(
                            *block_guid,
                        ))]);
                    }
                };
                for frame in output.frames {
                    if frame.to.is_none() {
                        result.owner.push(frame.body.clone());
                        result.observers.push(frame.body);
                    } else {
                        result.victim_frames.push(frame);
                    }
                }
            } else if emp_block == Some(*block_guid) {
                identity_magnet::refresh_fixed_combat_teams(room, mode);
                for frame in crate::arena_emp_silence::RoomEmpSilence::activate(
                    room,
                    &self.config.combat,
                    game.ticket,
                    *block_guid,
                    Instant::now(),
                ) {
                    result.owner.push(frame.body.clone());
                    result.observers.push(frame.body);
                }
            } else {
                match crate::arena_repulsion::activate(
                    room,
                    &self.config.combat,
                    game.ticket,
                    *block_guid,
                ) {
                    Ok(frames) => result.victim_frames.extend(frames),
                    Err(error) => eprintln!("repulsion could not apply in room {room_id}: {error:?}"),
                }
            }
        }
        let (_, victim_deliveries) =
            Self::split_arena_frames(room, std::mem::take(&mut result.victim_frames), None);
        let buff_decision = buff_request
            .as_ref()
            .filter(|_| message_id == 3041)
            .and_then(|request| {
                Self::combat_buff_decision(
                    &self.config.combat,
                    room,
                    game.ticket,
                    request,
                    &result,
                )
            });
        let phantom_deliveries = if let Some((block, prepared)) = prepared_phantom
            && buff_decision.is_some()
            && frames_contain_block(&result.owner, 1047, block)
        {
            let frames = room.phantom_decoys.commit(prepared);
            let (owner, observers) = Self::split_arena_frames(room, frames, Some(game.ticket));
            result.owner.extend(owner);
            observers
        } else {
            Vec::new()
        };
        let buff_cancel = buff_request.as_ref().and_then(|request| {
            let crate::arena::combat::CombatRequest::Cancel { block_guid } = request else {
                return None;
            };
            (message_id == 1036 && frames_contain_block(&result.owner, 345, *block_guid))
                .then_some(*block_guid)
        });
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        // `room` is no longer borrowed here; the light-box state lives in the
        // identity-side room state and can be toggled without aliasing it.
        let light_box_frames = if message_id == 3041 {
            match buff_request.as_ref() {
                Some(request) => self.light_box_toggle(room_id, game.ticket, request, &mut result)?,
                None => None,
            }
        } else {
            None
        };
        let mut victim_deliveries: BTreeMap<_, _> = victim_deliveries.into_iter().collect();
        let mut control_ticks = Vec::new();
        if !result.hits.is_empty() {
            let mut hit_frames = Vec::new();
            for hit in std::mem::take(&mut result.hits) {
                let applied = self.room_hit_tick(
                    room_id,
                    hit.outcome,
                    crate::arena_infinite::DamageSource::shot_by(
                        hit.attacker,
                        hit.weapon_type,
                    ),
                    unix_millis()? as f64 / 1000.0,
                )?;
                hit_frames.extend(applied.frames);
                // `ArenaRoom::hit_tick` returns frames only, but a capture
                // mode death can schedule a revival or finish the match in
                // the same tick. Keep those control events for the identity
                // reconcile pass without re-emitting the hit frames.
                if !applied.revivals.is_empty() || applied.ended {
                    control_ticks.push(crate::arena_infinite::ArenaTick {
                        revivals: applied.revivals,
                        ended: applied.ended,
                        ..Default::default()
                    });
                }
            }
            let (own, deliveries) = {
                let room = self
                    .rooms
                    .get(room_id)
                    .ok_or(IdentityError::WrongPhase)?;
                Self::split_arena_frames(room, hit_frames, Some(game.ticket))
            };
            result.owner.extend(own);
            for (ticket, frames) in deliveries {
                victim_deliveries.entry(ticket).or_default().extend(frames);
            }
        }
        for ticket in recipients {
            self.deliver(ticket, result.observers.clone())?;
        }
        for (ticket, frames) in victim_deliveries {
            self.deliver(ticket, frames)?;
        }
        for (ticket, frames) in copy_deliveries {
            self.deliver(ticket, frames)?;
        }
        for (ticket, frames) in phantom_deliveries {
            self.deliver(ticket, frames)?;
        }
        for output in copy_gravity {
            result.owner.extend(self.deliver_gravity_output(
                room_id, Some(game.ticket), None, Instant::now(), output,
            )?);
        }
        if vehicle_copied {
            for frame in self.remove_room_buffs_for_source(room_id, game.player.get() as u64) {
                self.broadcast_room(room_id, frame.clone(), Some(game.ticket))?;
                result.owner.push(frame);
            }
        }
        for control in control_ticks {
            result.owner.extend(
                self.apply_arena_tick(room_id, Some(game.ticket), control)?
                    .into_iter()
                    .map(|frame| frame.body),
            );
        }
        if let Some(frames) = light_box_frames {
            for frame in frames {
                result.owner.push(frame.clone());
                self.broadcast_room(room_id, frame, Some(game.ticket))?;
            }
        }
        if let Some(prepared) = prepared_nightingale
            && frames_contain_block(&result.owner, 1047, prepared.block_guid)
        {
            for body in self.commit_nightingale_1011(room_id, prepared)? {
                self.broadcast_room(room_id, body.clone(), Some(game.ticket))?;
                result.owner.push(body);
            }
        }
        if let Some(prepared) = prepared_smoke
            && frames_contain_block(&result.owner, 1047, prepared.block_guid)
        {
            for body in self.commit_smoke_11030(room_id, prepared)? {
                self.broadcast_room(room_id, body.clone(), Some(game.ticket))?;
                result.owner.push(body);
            }
        }
        if message_id == 3041
            && held_weapon_allowed
            && let Some((block, kind)) = control_block
            && frames_contain_block(&result.owner, 1047, block)
        {
            let now = Instant::now();
            let frames = if identity_frost::manages(kind, kind) {
                self.apply_frost(room_id, game.ticket, block, now)?
            } else if identity_healer::manages(kind, kind) {
                self.apply_healer(room_id, game.ticket, block, now)?
            } else {
                Vec::new()
            };
            for frame in frames {
                self.broadcast_room(room_id, frame.clone(), Some(game.ticket))?;
                result.owner.push(frame);
            }
        }
        let instrument_events = match (message_id, buff_request.as_ref()) {
            (
                3041,
                Some(crate::arena::combat::CombatRequest::Skill {
                    block_guid,
                    ..
                }),
            ) if !storage_delivered && frames_contain_block(&result.owner, 1047, *block_guid) => self
                .skill_instrument_events(room_id, game.ticket, *block_guid)?,
            (
                1036,
                Some(crate::arena::combat::CombatRequest::Cancel { block_guid }),
            ) => self.cancel_instrument_events(room_id, game.ticket, *block_guid)?,
            _ => Vec::new(),
        };
        for (to_owner, frame) in instrument_events {
            if to_owner {
                result.owner.push(frame.clone());
            }
            self.broadcast_room(room_id, frame, Some(game.ticket))?;
        }
        if let Some(decision) = buff_decision {
            match decision {
                CombatBuffDecision::Apply(cast) => {
                    for &(target, _) in &cast.targets {
                        if let Some(body) = self.apply_room_buff(room_id, &cast, target)? {
                            result.owner.push(body.clone());
                            self.broadcast_room(room_id, body, Some(game.ticket))?;
                        }
                    }
                }
                CombatBuffDecision::Blocked { skill, reason } => {
                    self.record_room_buff_blocked(room_id, skill, reason)?;
                }
            }
        }
        if let Some(block_guid) = buff_cancel {
            if gravity_block == Some(block_guid) {
                result
                    .owner
                    .extend(self.cancel_room_gravity_gun(room_id, game.ticket, block_guid)?);
            }
            if magnet_block == Some(block_guid) {
                result
                    .owner
                    .extend(self.cancel_room_magnet(room_id, game.ticket, block_guid)?);
            }
            for body in
                self.remove_room_buffs_for_block(room_id, game.player.get() as u64, block_guid)
            {
                result.owner.push(body.clone());
                self.broadcast_room(room_id, body, Some(game.ticket))?;
            }
        }
        Ok(result.owner.into_iter().map(encoded_response).collect())
    }

    fn record_skill_extra(&mut self, game: &GameSession, payload: &[u8]) {
        let Some(room) = game.arena else {
            return;
        };
        let Some((tank, block, params)) = parse_skill_extra(payload) else {
            return;
        };
        if tank != game.player.get() as u64 {
            return;
        }
        self.skill_extras.insert(
            SkillExtraKey {
                room,
                guid: tank,
                block,
            },
            params,
        );
        while self.skill_extras.len() > 1024 {
            let Some(first) = self.skill_extras.keys().next().copied() else {
                break;
            };
            self.skill_extras.remove(&first);
        }
    }

    fn game_arena_fire(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(payload, [0] | [1]) {
            return Err(IdentityError::Protocol);
        }
        let room = self
            .rooms
            .get(game.arena.ok_or(IdentityError::WrongPhase)?)
            .ok_or(IdentityError::WrongPhase)?;
        if !room.members[&game.ticket].entered {
            return Err(IdentityError::WrongPhase);
        }
        if room.members[&game.ticket].participation != crate::arena::Participation::Combat
            || room.members[&game.ticket].dismantled
            || (payload == [1]
                && room.has_spec_perm(
                    game.player.get() as u64,
                    crate::combat_status::COMBAT_SPEC_INVISIBLE,
                ))
            || room
                .infinite
                .as_ref()
                .and_then(|rules| rules.competitor(game.player.get() as u64))
                .is_some_and(|entry| !entry.alive)
        {
            return Ok(Vec::new());
        }
        let recipients: Vec<_> = room
            .members
            .iter()
            .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        let started = payload == [1] && room.match_type() == 1201;
        let body = crate::arena_messages::normal_fire(game.player.get() as u64, payload[0]);
        if started
            && let Some(room) = game.arena.and_then(|id| self.rooms.get_mut(id))
        {
            room.pk_1201_combat_started = true;
        }
        for ticket in recipients {
            self.deliver(ticket, vec![body.clone()])?;
        }
        Ok(Vec::new())
    }

    fn game_garage_core_sync(&self, player: PlayerId) -> Result<ClearFrame, IdentityError> {
        let cores = self
            .store
            .garage_cores(player)
            .map_err(IdentityError::Store)?;
        let mut body = fields::encode_uleb32(cores.len());
        for (garage, _) in &cores {
            body.extend(fields::encode_u32(*garage));
        }
        body.extend(fields::encode_uleb32(cores.len()));
        for (_, block_type) in cores {
            body.extend(fields::encode_u32(block_type));
        }
        response(1018, body)
    }

    fn game_select_garage_core(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let game_type = input.string()?;
        std::str::from_utf8(&game_type).map_err(|_| IdentityError::Protocol)?;
        let garage = input.u32()?;
        let block_type = input.u32()?;
        input.finish()?;
        if !crate::arena::combat::is_core(block_type) {
            return Err(IdentityError::Protocol);
        }
        self.store
            .set_garage_core(game.player, garage, block_type)
            .map_err(IdentityError::Store)?;
        Ok(vec![self.game_garage_core_sync(game.player)?])
    }

    fn game_init_core_sync(&self, player: PlayerId) -> Result<ClearFrame, IdentityError> {
        let cores = self
            .store
            .game_init_cores(player)
            .map_err(IdentityError::Store)?;
        let mut body = fields::encode_uleb32(cores.len());
        for (game_type, _) in &cores {
            body.extend(
                fields::encode_string(game_type.as_bytes()).map_err(|_| IdentityError::Protocol)?,
            );
        }
        body.extend(fields::encode_uleb32(cores.len()));
        for (_, block_type) in cores {
            body.extend(fields::encode_u32(block_type));
        }
        response(1019, body)
    }

    fn game_select_init_core(
        &self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let kind = input.string()?;
        let garage = input.u32()?;
        let block_type = input.u32()?;
        input.finish()?;
        let kind = std::str::from_utf8(&kind).map_err(|_| IdentityError::Protocol)?;
        let valid_garage = match kind {
            "single_train" => garage == 2,
            "train" => [3, 17, 4, 1, 18, 10, 5, 14, 15].contains(&garage),
            "football" => garage == identity_football_garage::FOOTBALL_GARAGE_MODE,
            _ => false,
        };
        if !valid_garage || !crate::arena::combat::is_core(block_type) {
            return Err(IdentityError::Protocol);
        }
        let mut plan = crate::trial_messages::BlueprintData::stage_core(b"", 0);
        plan.plan[0].block_type = block_type;
        self.config
            .combat
            .initial_health(garage, &plan)
            .map_err(|_| IdentityError::Protocol)?;
        self.store
            .set_game_init_core(game.player, kind, block_type)
            .map_err(IdentityError::Store)?;
        Ok(vec![self.game_init_core_sync(game.player)?])
    }

    /// Game4880 precedes Game1200 in the native 3v3 tutorial tank picker.
    /// The server has no matching request field for it, so retain the selected
    /// `info_tank_conf` row for the following 603 room.
    fn game_select_tutorial_tank(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected || game.arena.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let tank_id = input.u32()?;
        input.finish()?;
        if !TUTORIAL_3V3_TANKS.contains(&tank_id)
            || crate::world::recovered_tank_blueprint(tank_id).is_none()
        {
            return Err(IdentityError::Protocol);
        }
        game.tutorial_tank = Some(tank_id);
        Ok(Vec::new())
    }

    /// `3007 s_editor_state { is_open:uint8 }`. The client sends it whenever a
    /// garage editor opens or closes, in the lobby and in a match; answer with
    /// `1002 c_editor_state { player_id:uint64, is_open:uint8 }`.
    fn game_editor_state(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let [is_open] = payload else {
            return Err(IdentityError::Protocol);
        };
        if *is_open > 1 {
            return Err(IdentityError::Protocol);
        }
        let player = game.player;
        if let Some(trial) = game.trial.as_mut() {
            trial
                .handle(player, 3007, payload)
                .map_err(|_| IdentityError::Protocol)?;
            return Ok(Vec::new());
        }
        if game.arena.is_some() {
            // In a match the state is telemetry; the editor itself opens from
            // the 1015 answer to `3003 s_editor_request`. Opening the editor is
            // this member's rebuild path after Game3027.
            self.restore_member_tank(game);
            return Ok(Vec::new());
        }
        let mut body = wire::encode_message_id(1002).map_err(|_| IdentityError::Protocol)?;
        body.extend(fields::encode_u64(game.player.get() as u64));
        body.push(*is_open);
        let mut output = vec![encoded_response(body)];
        if *is_open == 1 {
            // The garage editor palette is the native bag (Game423), not the
            // lobby inventory pages; without it the editor shows no modules.
            let game_type = game
                .arena
                .and_then(|room_id| self.rooms.get(room_id))
                .and_then(|room| match room.match_type() {
                    400 => Some("single_train"),
                    300 | 301 => Some("train"),
                    _ => None,
                });
            output.push(encoded_response(
                crate::trial_messages::encode_item_sync_bag(
                    &self.private_editor_bag_for(game_type),
                ),
            ));
            output.push(encoded_response(
                crate::economy_messages::encode_add_skin(&self.private_skin_ids())
                    .map_err(|_| IdentityError::Protocol)?,
            ));
        }
        Ok(output)
    }

    fn private_editor_bag_for(
        &self,
        game_type: Option<&str>,
    ) -> Vec<crate::trial_messages::ItemAmount> {
        self.catalog
            .items()
            .iter()
            .filter(|item| {
                item.kind == crate::catalog::ItemKind::Module
                    && crate::players::module_visible_in_game_type(item.type_id, game_type)
            })
            .map(|item| crate::trial_messages::ItemAmount {
                type_id: item.type_id,
                amount: 999,
            })
            .collect()
    }

    /// Every catalogued module skin, sent with the original Game1181 shape.
    fn private_skin_ids(&self) -> Vec<u32> {
        self.catalog
            .items()
            .iter()
            .filter(|item| item.kind == crate::catalog::ItemKind::Skin)
            .map(|item| item.type_id)
            .collect()
    }

    /// Native in-match refit button: `3003 s_editor_request` with no payload.
    /// The client opens the editor from `1015 c_init_editor_tank`, which carries
    /// the member's current instantiated plan.
    fn game_editor_request(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        self.restore_member_tank(game);
        let (plan, items) = if let Some(trial) = game.trial.as_ref() {
            if game.phase != Phase::GameConnected || game.scene_id != trial.scene_id() {
                return Err(IdentityError::WrongPhase);
            }
            let plan = if let Some(room_id) = game.arena {
                self.rooms.get(room_id)
                    .and_then(|room| room.members.get(&game.ticket))
                    .ok_or(IdentityError::WrongPhase)?.plan.clone()
            } else {
                trial.plan()
            };
            let items = trial.editor_bag_for(&plan);
            (plan, items)
        } else if let Some(room_id) = game.arena {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let member = room
                .members
                .get(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered {
                return Err(IdentityError::WrongPhase);
            }
            let game_type = match room.match_type() {
                400 => Some("single_train"),
                300 | 301 => Some("train"),
                _ => None,
            };
            (member.plan.clone(), self.private_editor_bag_for(game_type))
        } else {
            return Err(IdentityError::WrongPhase);
        };
        // Stage and arena both open the editor using the native 1015 shape.
        let body = crate::trial_messages::encode_init_editor_tank(0, &plan, &[], 0)
            .map_err(|_| IdentityError::Protocol)?;
        // The bag must land before 1015: `sync_bag` only refreshes the editor
        // palette while an editor tank exists, and nothing re-runs it later.
        Ok(vec![
            encoded_response(crate::trial_messages::encode_item_sync_bag(&items)),
            encoded_response(body),
        ])
    }

    /// Native garage create button: `4654 s_create_blueprint(index:uint32)`.
    ///
    /// The private server acknowledges the slot with `1254`.  Blueprint data
    /// itself is persisted by the `4650` save the client emits from the editor.
    fn game_create_blueprint(payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let index = input.u32()?;
        input.finish()?;
        let mut out = wire::encode_message_id(1254).map_err(|_| IdentityError::Protocol)?;
        // 1251/1252/1253 encode result=1 for success.
        out.push(1);
        out.extend(fields::encode_u32(index));
        Ok(vec![encoded_response(out)])
    }

    fn game_save_blueprint(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let request = crate::blueprint_codec::decode_save_blueprint(payload)
            .map_err(|_| IdentityError::Protocol)?;
        self.store
            .account_inventory(game.player)
            .map_err(IdentityError::Store)?
            .validate_blueprint_ownership(&self.catalog, &request.blueprint)
            .map_err(|_| IdentityError::Protocol)?;
        // Scene GUIDs in another member's tank never authorize this player's save.
        if let Some(room_id) = game.arena {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            for (ticket, member) in &room.members {
                if *ticket != game.ticket
                    && request
                        .blueprint
                        .plan
                        .iter()
                        .any(|block| member.plan.plan.iter().any(|other| other.id == block.id))
                {
                    return Err(IdentityError::Protocol);
                }
            }
        }
        let record = crate::blueprints::record_from_blueprint(&request.blueprint)
            .map_err(|_| IdentityError::Protocol)?;
        self.store
            .save_blueprint(game.player, &record)
            .map_err(IdentityError::Store)?;
        Ok(vec![encoded_response(
            crate::blueprints::encode_save_blueprint_response(&record),
        )])
    }

    /// The native arena preparation page sends (0,0) before matching. This
    /// leaves the persisted combat choice in use without creating a vehicle.
    fn game_combat_garage(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let mode = input.u32()?;
        let index = input.u32()?;
        input.finish()?;
        eprintln!("combat_garage_select garage_type={mode} blueprint_id={index}");
        if mode == 0 && index == 0 {
            return Ok(Vec::new());
        }
        if ![2, 3, 17, 4, 1, 18, 10, 5, 14, 15].contains(&mode)
            || (index != 0 && crate::blueprints::garage_mode(index) != mode)
        {
            return Err(IdentityError::Protocol);
        }
        game.creative_garage = Some(mode);
        let selected = if index == 0 {
            self.store
                .selected_blueprint(game.player, mode)
                .map_err(IdentityError::Store)?
        } else {
            Some(index)
        };
        // A native empty-garage selection is valid and creates no vehicle.
        if let Some(index) = selected {
            if mode == identity_football_garage::FOOTBALL_GARAGE_MODE {
                if !self.football_blueprint(game.player, Some(index))?.stored {
                    return Ok(Vec::new());
                }
            } else {
                self.stored_plan(game.player, index)?;
            }
            self.store
                .select_blueprint(game.player, mode, index)
                .map_err(IdentityError::Store)?;
            let in_creative = game
                .arena
                .and_then(|id| self.rooms.get(id))
                .is_some_and(|room| matches!(room.match_type(), 300 | 301 | 400));
            if !in_creative && [17, 4, 1, 18, 10, 5].contains(&mode) {
                self.store
                    .select_combat_blueprint(game.player, index)
                    .map_err(IdentityError::Store)?;
            }
        }
        Ok(Vec::new())
    }

    fn game_test_drive(
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if game.phase != Phase::GameConnected || game.arena.is_some() {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let tank_cid = input.u32()?;
        input.finish()?;
        if !TEST_DRIVE_TANK_CIDS.contains(&tank_cid) {
            return Err(IdentityError::Protocol);
        }
        // A recovered shop row is kept only in this session. If the original
        // tank row is absent, retain the prior 402 garage fallback.
        game.shop_test_drive_tank = crate::world::recovered_tank_blueprint(tank_cid)
            .map(|_| tank_cid);
        // A true result makes the native client request match type 402.
        Ok(vec![response(1261, vec![1])?])
    }

    fn observe_targets(
        room: &crate::arena::ArenaRoom,
        observer: u64,
        mode: Option<&modes::ModeMatch>,
    ) -> Vec<(u64, Vec<u8>)> {
        let mut targets: Vec<_> = room
            .members
            .values()
            .filter_map(|member| {
                let guid = member.player.id.get() as u64;
                (guid != 0
                    && guid != observer
                    && member.entered
                    && member.participation == crate::arena::Participation::Combat
                    && room
                        .infinite
                        .as_ref()
                        .and_then(|rules| rules.competitor(guid))
                        .is_none_or(|entry| entry.alive)
                    && mode
                        .and_then(|mode| mode.participant_alive(guid))
                        .is_none_or(|alive| alive))
                .then(|| (guid, member.player.name.as_bytes().to_vec()))
            })
            .collect();
        for guid in room.bots.guids() {
            if guid != 0
                && guid != observer
                && let Some(actor) = room.bots.actor(guid)
                && actor.is_alive()
                && mode
                    .and_then(|mode| mode.participant_alive(guid))
                    .is_none_or(|alive| alive)
            {
                targets.push((guid, actor.name().to_vec()));
            }
        }
        targets
    }

    fn set_room_spectator_target(
        &mut self,
        ticket: &[u8; 32],
        room_id: crate::arena::RoomId,
        target: u64,
        name: &[u8],
    ) -> Result<Vec<u8>, IdentityError> {
        self.capture_spectators.set_target(ticket, target);
        if let Some(member) = self
            .rooms
            .get_mut(room_id)
            .and_then(|room| room.members.get_mut(ticket))
        {
            member.participation = crate::arena::Participation::Observing(target);
        }
        crate::arena_messages::observe_target(target, name).map_err(|_| IdentityError::Protocol)
    }

    /// Game4853 sets an exact spectator target from the native spectate list.
    fn game_set_spectate_target(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let guid = input.u64()?;
        input.finish()?;
        if let Some(entry) = self.capture_spectators.get(&game.ticket) {
            let observer = game.player.get() as u64;
            let Some(room) = self.rooms.get(entry.room_id) else {
                return Err(IdentityError::WrongPhase);
            };
            let targets = crate::capture_spectator::observe_targets(room, observer);
            let Some((target, name)) = targets.into_iter().find(|entry| entry.0 == guid) else {
                return Ok(Vec::new());
            };
            let frame =
                self.set_room_spectator_target(&game.ticket, entry.room_id, target, &name)?;
            return Ok(vec![encoded_response(frame)]);
        }
        let Some(room_id) = game.arena else {
            return Err(IdentityError::WrongPhase);
        };
        let observer = game.player.get() as u64;
        let Some(room) = self.rooms.get(room_id) else {
            return Err(IdentityError::WrongPhase);
        };
        let capture_room = matches!(room.match_type(), 600 | 602 | 603 | 604);
        if capture_room {
            let mode = self.mode_matches.get(&room_id);
            if mode.and_then(|mode| mode.participant_alive(observer)) != Some(false) {
                return Ok(Vec::new());
            }
            let Some((target, name)) = Self::observe_targets(room, observer, mode)
                .into_iter()
                .find(|entry| entry.0 == guid)
            else {
                return Ok(Vec::new());
            };
            let frame = self.set_room_spectator_target(&game.ticket, room_id, target, &name)?;
            return Ok(vec![encoded_response(frame)]);
        }
        let target = room
            .members
            .values()
            .find(|member| member.player.id.get() as u64 == guid && member.entered)
            .map(|member| (guid, member.player.name.as_bytes().to_vec()))
            .or_else(|| {
                room.bots
                    .actor(guid)
                    .map(|actor| (guid, actor.name().to_vec()))
            })
            .filter(|(guid, _)| *guid != observer);
        let Some((target, name)) = target else {
            return Ok(Vec::new());
        };
        if let Some(member) = self
            .rooms
            .get_mut(room_id)
            .and_then(|room| room.members.get_mut(&game.ticket))
        {
            member.participation = crate::arena::Participation::Observing(target);
        }
        Ok(vec![encoded_response(
            crate::arena_messages::observe_target(target, &name)
                .map_err(|_| IdentityError::Protocol)?,
        )])
    }

    fn game_observe(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        if let Some(entry) = self.capture_spectators.get(&game.ticket) {
            let observer = game.player.get() as u64;
            if message_id == 4850 {
                return self.leave_room_spectator(game, true);
            }
            let Some(room) = self.rooms.get(entry.room_id) else {
                return Err(IdentityError::WrongPhase);
            };
            let targets = crate::capture_spectator::observe_targets(room, observer);
            let previous = entry.target;
            if message_id == 4852 {
                let target = targets
                    .iter()
                    .find(|target| target.0 == previous)
                    .cloned()
                    .or_else(|| targets.first().cloned());
                let mut output = vec![
                    encoded_response(crate::capture_spectator::encode_set_is_spectator(true)),
                    encoded_response(crate::capture_spectator::encode_observe_start(true, false)),
                    encoded_response(crate::arena_messages::toggle_simulate(0, false)),
                ];
                if let Some((target, name)) = target {
                    let frame =
                        self.set_room_spectator_target(&game.ticket, entry.room_id, target, &name)?;
                    output.push(encoded_response(frame));
                }
                output.push(encoded_response(
                    crate::capture_spectator::encode_observe_list(
                        &targets.iter().map(|entry| entry.0).collect::<Vec<_>>(),
                    ),
                ));
                return Ok(output);
            }
            let next = crate::capture_spectator::next_target(
                &targets,
                (previous != 0).then_some(previous),
                None,
            );
            if let Some((target, name)) = next {
                let frame =
                    self.set_room_spectator_target(&game.ticket, entry.room_id, target, &name)?;
                return Ok(vec![encoded_response(frame)]);
            }
            return Ok(vec![encoded_response(
                crate::capture_spectator::encode_observe_list(&[]),
            )]);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let room = self
            .rooms
            .get_mut(room_id)
            .ok_or(IdentityError::WrongPhase)?;
        let capture_room = matches!(room.match_type(), 600 | 602 | 603 | 604);
        if (!capture_room && room.match_type() != 700) || !room.members[&game.ticket].entered {
            return Err(IdentityError::WrongPhase);
        }
        let observer = game.player.get() as u64;
        let current = room.members[&game.ticket].participation;
        if capture_room && message_id == 4850 {
            let dead = self
                .mode_matches
                .get(&room_id)
                .and_then(|mode| mode.participant_alive(observer))
                == Some(false);
            if !matches!(current, crate::arena::Participation::Observing(_)) && !dead {
                return Ok(Vec::new());
            }
            let now = unix_millis()? as f64 / 1000.0;
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            let remaining_finish = member
                .capture_selection_deadline
                .filter(|deadline| *deadline > now)
                .or_else(|| {
                    self.mode_matches
                        .get(&room_id)
                        .and_then(|mode| mode.capture_death_state(observer))
                        .map(|(_, deadline)| deadline)
                })
                .unwrap_or(now + CAPTURE_SELECTION_SECONDS);
            member.participation = crate::arena::Participation::Choosing;
            member.capture_selection_deadline = None;
            member.capture_selection_preparing = false;
            return Ok(vec![
                encoded_response(crate::arena_messages::observe_end()),
                encoded_response(crate::arena_messages::toggle_simulate(0, false)),
                encoded_response(crate::arena_messages::select_combat_blueprint(
                    &[17, 4, 1, 18, 10, 5],
                    remaining_finish,
                )),
            ]);
        }
        if !capture_room && room.match_type() != 700 {
            return Err(IdentityError::WrongPhase);
        }
        let mode = self.mode_matches.get(&room_id);
        if capture_room && mode.and_then(|mode| mode.participant_alive(observer)) != Some(false) {
            return Ok(Vec::new());
        }
        let targets = Self::observe_targets(room, observer, mode);
        let state = match current {
            crate::arena::Participation::Choosing => "choosing",
            crate::arena::Participation::Combat => "combat",
            crate::arena::Participation::Observing(_) => "observing",
        };
        eprintln!(
            "observe request messageId={message_id} current={state} entered={} matchType={} targets_count={}",
            room.members[&game.ticket].entered,
            room.match_type(),
            targets.len()
        );
        if message_id == 4850 {
            if !matches!(current, crate::arena::Participation::Observing(_)) {
                return Ok(Vec::new());
            }
            room.members.get_mut(&game.ticket).unwrap().participation =
                crate::arena::Participation::Choosing;
            eprintln!("observe response ids=1462,111,1300");
            return Ok(vec![
                encoded_response(crate::arena_messages::observe_end()),
                encoded_response(crate::arena_messages::toggle_simulate(0, false)),
                encoded_response(crate::arena_messages::select_combat_blueprint(
                    &[17, 4, 1, 18, 10, 5],
                    0.0,
                )),
            ]);
        }
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let previous = match current {
            crate::arena::Participation::Observing(guid) => Some(guid),
            _ => None,
        };
        if message_id == 4851 && previous.is_none() {
            return Ok(Vec::new());
        }
        let index = previous
            .and_then(|guid| targets.iter().position(|entry| entry.0 == guid))
            .map_or(0, |index| (index + 1) % targets.len());
        let (guid, name) = &targets[index];
        let target = crate::arena_messages::observe_target(*guid, name)
            .map_err(|_| IdentityError::Protocol)?;
        room.members.get_mut(&game.ticket).unwrap().participation =
            crate::arena::Participation::Observing(*guid);
        let mut output = Vec::new();
        if previous.is_none() {
            output.push(encoded_response(crate::arena_messages::observe_start()));
        }
        output.push(encoded_response(target));
        if previous.is_none() {
            // A spectator has no locally driven tank.
            output.push(encoded_response(crate::arena_messages::toggle_simulate(
                0, false,
            )));
            eprintln!("observe response ids=1461,1460,111");
        } else {
            eprintln!("observe response ids=1460");
        }
        Ok(output)
    }

    /// Closes the initial capture garage window. The entry tank already
    /// exists, so the transition republishes the selected body with Game1000
    /// and Game1602 instead of creating a second hero entity.
    fn complete_capture_tank_selections(
        &mut self,
        room_id: crate::arena::RoomId,
        local: Option<crate::arena::MemberId>,
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let now = unix_millis()? as f64 / 1000.0;
        if self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_ended)
        {
            return Ok(Vec::new());
        }
        let preparing = self
            .mode_matches
            .get(&room_id)
            .is_some_and(modes::ModeMatch::is_preparing_capture);
        let mut selected = Vec::new();
        {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            for (ticket, member) in room.members.iter_mut() {
                let Some(deadline) = member.capture_selection_deadline else {
                    continue;
                };
                if !member.entered
                    || member.participation != crate::arena::Participation::Choosing
                    || (now < deadline && !(member.capture_selection_preparing && !preparing))
                {
                    continue;
                }
                let guid = member.player.id.get() as u64;
                if self
                    .mode_matches
                    .get(&room_id)
                    .and_then(|mode| mode.participant_alive(guid))
                    == Some(false)
                {
                    continue;
                }
                member.plan = member.respawn_plan.clone();
                member.repair_plan = member.plan.clone();
                member.health = self
                    .config
                    .combat
                    .initial_health(crate::blueprints::garage_mode(member.plan.id), &member.plan)
                    .map_err(|_| IdentityError::Protocol)?;
                member.skills.clear();
                member.barrels.clear();
                member.participation = crate::arena::Participation::Combat;
                member.capture_selection_deadline = None;
                member.capture_selection_preparing = false;
                let body = crate::arena_messages::update_tank(
                    member,
                    crate::arena_messages::plan_mass(&self.config.combat, &member.plan),
                    crate::trial_messages::TankUpdateSource::Init3,
                    &self.config.combat,
                )
                .map_err(|_| IdentityError::Protocol)?;
                selected.push((*ticket, guid, body, member.snapshot));
            }
        }
        if selected.is_empty() {
            return Ok(Vec::new());
        }
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .ok_or(IdentityError::WrongPhase)?
            .members
            .iter()
            .filter(|(_, member)| member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        let mut own = Vec::new();
        for (ticket, guid, body, snapshot) in selected {
            let pose = crate::arena_messages::physics_full(guid, &snapshot);
            for recipient in &recipients {
                if Some(*recipient) == local {
                    own.push(encoded_response(body.clone()));
                    own.push(encoded_response(pose.clone()));
                } else {
                    self.deliver(*recipient, vec![body.clone(), pose.clone()])?;
                }
            }
            let owner_frames = vec![
                crate::arena_messages::combat_blueprint_updated(),
                crate::arena_messages::toggle_simulate(snapshot.frame_cnt, true),
                crate::arena_messages::client_kinematic(snapshot.frame_cnt, 0),
            ];
            if Some(ticket) == local {
                own.extend(owner_frames.into_iter().map(encoded_response));
            } else {
                self.deliver(ticket, owner_frames)?;
            }
        }
        Ok(own)
    }

    fn room_combatant_name(room: &crate::arena::ArenaRoom, guid: u64) -> Option<String> {
        room.members
            .values()
            .find(|member| member.player.id.get() as u64 == guid)
            .map(|member| member.player.name.clone())
            .or_else(|| {
                room.bots
                    .actor(guid)
                    .map(|actor| String::from_utf8_lossy(actor.name()).into_owned())
            })
    }

    fn mode_kill_goal(&self, room_id: crate::arena::RoomId) -> u32 {
        let Some(room) = self.rooms.get(room_id) else {
            return 0;
        };
        let Some(rule) = modes::registry::get(room.match_type()) else {
            return 0;
        };
        match rule.scoring {
            modes::registry::ScoreRule::TeamKills { target }
            | modes::registry::ScoreRule::IndividualKills { target } => u32::from(target),
            _ => 0,
        }
    }

    fn death_report_body(
        &self,
        room_id: crate::arena::RoomId,
        victim: u64,
        source: crate::arena_infinite::DamageSource,
    ) -> Option<Result<Vec<u8>, IdentityError>> {
        let room = self.rooms.get(room_id)?;
        let victim_name = Self::room_combatant_name(room, victim)?;
        if source.player_id != 0
            && source.player_id != victim
            && let Some(killer_name) = Self::room_combatant_name(room, source.player_id)
        {
            return Some(
                crate::broadcast::encode_eliminate(
                    source.player_id,
                    &killer_name,
                    "",
                    victim,
                    &victim_name,
                    "",
                    self.mode_kill_goal(room_id),
                )
                .map_err(|_| IdentityError::Protocol),
            );
        }
        let report = if source.source_type == DMG_SRC_CIRCLE_OF_POISON {
            crate::broadcast::encode_circle_poison_die(victim, &victim_name, "")
        } else {
            crate::broadcast::encode_fall_die(victim, &victim_name, "")
        };
        Some(report.map_err(|_| IdentityError::Protocol))
    }

    fn broadcast_to_entered(
        &mut self,
        room_id: crate::arena::RoomId,
        body: Vec<u8>,
    ) -> Result<(), IdentityError> {
        let recipients: Vec<_> = self
            .rooms
            .get(room_id)
            .ok_or(IdentityError::WrongPhase)?
            .members
            .iter()
            .filter(|(_, member)| member.entered)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in recipients {
            self.deliver(ticket, vec![body.clone()])?;
        }
        Ok(())
    }

    /// Event hook for the native airdrop occupancy report.
    pub(crate) fn broadcast_airdrop_occupy(
        &mut self,
        room_id: crate::arena::RoomId,
        operator: u64,
    ) -> Result<(), IdentityError> {
        let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
        let Some(name) = Self::room_combatant_name(room, operator) else {
            return Ok(());
        };
        let body = crate::broadcast::encode_airdrop_occupy(operator, &name)
            .map_err(|_| IdentityError::Protocol)?;
        self.broadcast_to_entered(room_id, body)
    }

    /// Event hook for the multi-tower overtime transition.
    pub(crate) fn broadcast_multi_tower_overtime(
        &mut self,
        room_id: crate::arena::RoomId,
    ) -> Result<(), IdentityError> {
        let multi_tower = matches!(
            self.rooms
                .get(room_id)
                .ok_or(IdentityError::WrongPhase)?
                .match_type(),
            605..=610
        );
        if multi_tower {
            self.broadcast_to_entered(
                room_id,
                crate::broadcast::encode_multi_tower_enter_overtime(),
            )?;
        }
        Ok(())
    }

    fn game_select_blueprint(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        let index = input.u32()?;
        input.finish()?;
        if game.arena.and_then(|id| self.rooms.get(id)).is_some_and(|room| {
            room.match_type() == 1201 && room.pk_1201_combat_started
        }) {
            eprintln!("pk 1201 selection rejected after the private combat boundary");
            return Ok(vec![encoded_response(identity_pk_1201_guard::battle_selection_denied())]);
        }
        let mode = crate::blueprints::garage_mode(index);
        let mut football = false;
        let mut party_test = false;
        if let Some(room_id) = game.arena {
            let room = self.rooms.get(room_id).ok_or(IdentityError::WrongPhase)?;
            let party_editor = room.party_editor.is_some();
            let party_choice = identity_party_test_garage::party_test_garage_allowed(
                room,
                game.party_editor,
                message_id,
                mode,
            );
            party_test = party_choice.is_some();
            let allowed = party_choice.unwrap_or_else(|| {
                identity_football_garage::arena_blueprint_allowed(
                    room.match_type(),
                    party_editor,
                    mode,
                )
            });
            if !allowed {
                return Err(IdentityError::Protocol);
            }
            football = identity_football_garage::is_football_match(room.match_type(), party_editor);
        }
        let (stored, persist_selection) = if football {
            let choice = self.football_blueprint(game.player, Some(index))?;
            (choice.plan, choice.stored)
        } else {
            (self.stored_plan(game.player, index)?, !party_test)
        };
        let stored = self.config.combat.with_default_skill_plan(&stored);
        let pk_selection = if let Some(room) = game.arena.and_then(|id| self.rooms.get(id))
            && room.match_type() == 1201
        {
            let selection = crate::arena::instantiate_blueprint(&stored);
            let Some(pose) = identity_pk_1201_scene::selected_pose(room, game.ticket, &selection) else {
                eprintln!("pk 1201 rejected selection without a supported separated pose");
                return Ok(vec![encoded_response(identity_pk_1201_guard::battle_selection_denied())]);
            };
            Some((selection, pose))
        } else {
            None
        };
        if persist_selection {
            self.store
                .select_blueprint(game.player, mode, index)
                .map_err(IdentityError::Store)?;
        }
        if !party_test && [17, 4, 1, 18, 10, 5].contains(&mode) {
            self.store
                .select_combat_blueprint(game.player, index)
                .map_err(IdentityError::Store)?;
        }
        let mut output = vec![encoded_response(crate::arena_messages::selected_blueprint(index))];
        if let Some(room_id) = game.arena {
            output.insert(
                0,
                encoded_response(crate::trial_messages::encode_combat_garage_mode(mode)),
            );
            let restored = self.restore_vehicle_copy(room_id, game.ticket)?;
            output.splice(..0, restored);
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let empty_infinite_room =
                matches!(room.match_type(), 700..=704) && room.bots.guids().is_empty();
            let capture_room = matches!(room.match_type(), 600 | 602 | 603 | 604);
            let infinite_family = matches!(room.match_type(), 700..=704);
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            let first_combat_selection = empty_infinite_room
                && member.entered
                && member.participation != crate::arena::Participation::Combat
                && matches!(message_id, 4673 | 4675);
            let first_infinite_selection = infinite_family
                && member.entered
                && member.participation == crate::arena::Participation::Choosing
                && matches!(message_id, 4673 | 4675);
            // A garage choice is a respawn loadout, not a live rebuild. Capture
            // rooms must keep their current tank through the preparation window,
            // death and spectating; a live selection likewise only affects the
            // next tank. The 700 family keeps its first selection behavior.
            let defer_to_respawn = member.entered
                && (capture_room
                    || (member.participation != crate::arena::Participation::Combat
                        && !first_infinite_selection));
            let (scene_plan, pk_pose) = match pk_selection {
                Some((selection, pose)) => (selection, Some(pose)),
                None => (crate::arena::instantiate_blueprint(&stored), None),
            };
            if defer_to_respawn {
                member.respawn_plan = scene_plan;
            } else {
                member.dismantled = false;
                let health = self
                    .config
                    .combat
                    .initial_health(mode, &scene_plan)
                    .map_err(|_| IdentityError::Protocol)?;
                member.plan = scene_plan;
                if let Some((position, rotation)) = pk_pose {
                    member.snapshot.pos = position;
                    member.snapshot.rotation = rotation;
                    member.snapshot.velocity = [0.0; 3];
                    member.snapshot.angular_velocity = [0.0; 3];
                    member.last_relayed_physics_frame = None;
                }
                room.aero_toggles.remove_owner(game.player.get() as u64);
                member.beacon.clear();
                if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                    pending.remove(&game.ticket);
                }
                member.repair_plan = member.plan.clone();
                member.respawn_plan = member.plan.clone();
                member.health = health;
                member.skills.clear();
                member.barrels.clear();
                if matches!(message_id, 4673 | 4675) {
                    member.participation = crate::arena::Participation::Combat;
                }
            }
            if member.entered && !defer_to_respawn {
                let body = crate::arena_messages::update_tank(
                    member,
                    crate::arena_messages::plan_mass(&self.config.combat, &member.plan),
                    crate::trial_messages::TankUpdateSource::Init3,
                    &self.config.combat,
                )
                .map_err(|_| IdentityError::Protocol)?;
                output.push(encoded_response(body.clone()));
                if matches!(message_id, 4673 | 4675) {
                    output.push(encoded_response(
                        crate::arena_messages::combat_blueprint_updated(),
                    ));
                }
                if capture_room || first_infinite_selection || pk_pose.is_some() {
                    // Game1000 installs a new body. Seed that body with the
                    // member's current pose before releasing its local physics.
                    output.push(encoded_response(crate::arena_messages::physics_full(
                        member.player.id.get() as u64,
                        &member.snapshot,
                    )));
                    if first_infinite_selection {
                        output.push(encoded_response(crate::arena_messages::toggle_simulate(
                            member.snapshot.frame_cnt,
                            true,
                        )));
                    }
                    output.push(encoded_response(crate::arena_messages::client_kinematic(
                        member.snapshot.frame_cnt,
                        0,
                    )));
                }
                let recipients: Vec<_> = room
                    .members
                    .iter()
                    .filter(|(ticket, member)| **ticket != game.ticket && member.entered)
                    .map(|(ticket, _)| *ticket)
                    .collect();
                let pose_frame = pk_pose.map(|_| {
                    crate::arena_messages::physics_full(game.player.get() as u64, &room.members[&game.ticket].snapshot)
                });
                for ticket in recipients {
                    let mut frames = vec![body.clone()];
                    frames.extend(pose_frame.iter().cloned());
                    self.deliver(ticket, frames)?;
                }
            }
            if first_combat_selection {
                output.extend(
                    self.reconcile_room_bots(room_id, Some(game.ticket))?
                        .into_iter()
                        .map(encoded_response),
                );
            }
        }
        Ok(output)
    }

    /// Game3000 `s_save_tank { plan:blueprint_data, close_panel:uint8 }`: the
    /// in-match editor's Apply button. The scene tank is rebuilt from the new
    /// body, preserving scene block identity and health where possible.
    fn game_save_tank(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let (mut plan, close_panel) = crate::blueprint_codec::decode_save_tank(payload)
            .map_err(|_| IdentityError::Protocol)?;
        if game.arena.and_then(|id| self.rooms.get(id)).is_some_and(|room| {
            room.match_type() == 1201 && room.pk_1201_combat_started
        }) {
            eprintln!("pk 1201 editor apply rejected after the private combat boundary");
            return Ok(vec![encoded_response(identity_pk_1201_guard::battle_selection_denied())]);
        }
        if let Some(trial) = game.trial.as_mut() {
            if game.phase != Phase::GameConnected || game.scene_id != trial.scene_id() {
                return Err(IdentityError::WrongPhase);
            }
            identity_stage_editor::bind_trial_controls(trial.stage(), &mut plan, &self.config.combat);
            if trial.first_stage_task_is(41) {
                let mut stage_plan = plan.clone();
                stage_plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_first_stage_plan(&stage_plan) {
                    return Err(IdentityError::Protocol);
                }
            }
            if matches!(trial.stage(), crate::trial::WAVE_STAGE_ID | crate::trial::JET_STAGE_ID) {
                plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_stage_plan(&plan, trial.stage()) {
                    return Err(IdentityError::Protocol);
                }
            }
            if trial.stage() == crate::trial::MELEE_STAGE_ID {
                let mut stage_plan = plan.clone();
                stage_plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_melee_stage_plan(&stage_plan) {
                    return Err(IdentityError::Protocol);
                }
            }
            if trial.stage() == crate::trial::EMP_STAGE_ID {
                let mut stage_plan = plan.clone();
                stage_plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_emp_stage_plan(&stage_plan) {
                    return Err(IdentityError::Protocol);
                }
            }
            if trial.stage() == crate::trial::SHIELD_STAGE_ID {
                let mut stage_plan = plan.clone();
                stage_plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_shield_stage_plan(&stage_plan) {
                    return Err(IdentityError::Protocol);
                }
            }
            let progress = if trial.stage() == crate::trial::DELETE_STAGE_ID {
                plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_delete_stage_plan(&plan) {
                    return Err(IdentityError::Protocol);
                }
                let (_, completed) = trial.record_delete_stage_plan(plan);
                if completed {
                    vec![
                        crate::trial_messages::encode_task_update(61, 0, 1),
                        crate::trial_messages::encode_task_finish(61),
                        crate::trial_messages::encode_task_add(62),
                    ]
                } else {
                    Vec::new()
                }
            } else if trial.stage() == crate::trial::BUILDER_STAGE_ID {
                plan.id = crate::trial::STAGE_SLOT_BLUEPRINT_ID;
                if !identity_stage_editor::valid_builder_stage_plan(&plan) {
                    return Err(IdentityError::Protocol);
                }
                let (_, completed) = trial.record_builder_stage_plan(plan);
                if completed {
                    vec![
                        crate::trial_messages::encode_task_update(1280, 0, 1),
                        crate::trial_messages::encode_task_finish(1280),
                        crate::trial_messages::encode_task_add(1200),
                    ]
                } else {
                    Vec::new()
                }
            } else {
                trial.apply_plan(plan);
                trial.advance_first_stage_refit()
            };
            let plan = trial.plan();
            if let Some(room_id) = game.arena {
                let (frames, recipients) = self.refit_member_plan(
                    room_id,
                    game.ticket,
                    plan,
                    crate::trial_messages::TankUpdateSource::Editor1,
                )?;
                for ticket in recipients {
                    self.deliver(ticket, frames.clone())?;
                }
                let mut messages: Vec<_> = frames.into_iter().map(encoded_response).collect();
                if close_panel == 1 {
                    messages.push(encoded_response(crate::arena_messages::editor_close()));
                }
                messages.extend(progress.into_iter().map(encoded_response));
                return Ok(messages);
            }
            let body = crate::arena_messages::update_tank_plan(
                game.player.get() as u64,
                &plan,
                crate::arena_messages::plan_mass(&self.config.combat, &plan),
                crate::trial_messages::TankUpdateSource::Editor1,
                &self.config.combat,
                crate::blueprints::garage_mode(plan.id),
            )
            .map_err(|_| IdentityError::Protocol)?;
            let mut messages = vec![encoded_response(body)];
            if close_panel == 1 {
                messages.push(encoded_response(crate::arena_messages::editor_close()));
            }
            messages.extend(progress.into_iter().map(encoded_response));
            return Ok(messages);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let mut restored = self.restore_vehicle_copy(room_id, game.ticket)?;
        plan.id = {
            let room = self
                .rooms
                .get_mut(room_id)
                .ok_or(IdentityError::WrongPhase)?;
            let training = room.match_type() == 400 && room.map_scene_id() == 203;
            let member = room
                .members
                .get_mut(&game.ticket)
                .ok_or(IdentityError::WrongPhase)?;
            if !member.entered {
                return Err(IdentityError::WrongPhase);
            }
            // Game3000 applies an edited body: the tank exists again for sync.
            if training && !member.dismantled {
                crate::arena::match_refit_blocks(&member.plan, &mut plan);
            }
            member.dismantled = false;
            let mut reused = std::collections::BTreeSet::new();
            for block in &mut plan.plan {
                if !member
                    .plan
                    .plan
                    .iter()
                    .any(|old| old.id == block.id && old.block_type == block.block_type)
                    || !reused.insert(block.id)
                {
                    block.id = crate::world::next_entity_guid();
                }
            }
            member.plan.id
        };
        // The refit only corrects posture: the new blueprint replaces the scene
        // body in place, keeping the pose and momentum the client reported.
        let (mut messages, recipients) = self.refit_member_plan(
            room_id,
            game.ticket,
            plan,
            crate::trial_messages::TankUpdateSource::Editor1,
        )?;
        for ticket in recipients {
            self.deliver(ticket, messages.clone())?;
        }
        if close_panel == 1 {
            messages.push(crate::arena_messages::editor_close());
        }
        restored.extend(messages.into_iter().map(encoded_response));
        Ok(restored)
    }

    /// Game3005 `s_close_without_save { plan:blueprint_data }`: the editor's
    /// exit button. The body is validated and dropped; the scene plan and the
    /// reply closes only the requesting player's editor.
    fn game_close_without_save(
        &mut self,
        game: &GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        crate::blueprint_codec::decode_close_without_save(payload)
            .map_err(|_| IdentityError::Protocol)?;
        if let Some(trial) = game.trial.as_ref() {
            if game.phase != Phase::GameConnected || game.scene_id != trial.scene_id() {
                return Err(IdentityError::WrongPhase);
            }
            return Ok(vec![
                encoded_response(crate::arena_messages::editor_close()),
            ]);
        }
        let room_id = game.arena.ok_or(IdentityError::WrongPhase)?;
        let entered = self
            .rooms
            .get(room_id)
            .and_then(|room| room.members.get(&game.ticket))
            .is_some_and(|member| member.entered);
        if !entered {
            return Err(IdentityError::WrongPhase);
        }
        // Closing the in-match editor publishes the rebuilt tank again.
        self.restore_member_tank(game);
        Ok(vec![
            encoded_response(crate::arena_messages::editor_close()),
        ])
    }

    /// Game4631 is accepted while a trial is active; the client owns the
    /// countdown, so this only records that the stage started.
    fn game_stage_start(
        &mut self,
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !payload.is_empty() {
            return Err(IdentityError::Protocol);
        }
        let trial = game.trial.as_mut().ok_or(IdentityError::Protocol)?;
        trial.start().map_err(|_| IdentityError::Protocol)?;
        if matches!(trial.stage(), crate::trial::FIRST_STAGE_ID | crate::trial::DELETE_STAGE_ID | crate::trial::LEAP_STAGE_ID | crate::trial::JET_STAGE_ID | crate::trial::WAVE_STAGE_ID | crate::trial::MELEE_STAGE_ID | crate::trial::EMP_STAGE_ID | crate::trial::SHIELD_STAGE_ID | crate::trial::BUILDER_STAGE_ID)
            && game.arena.is_none()
        {
            let player = self.store.load(game.player).map_err(IdentityError::Store)?;
            let plan = trial.plan();
            let health = self.config.combat
                .initial_health(crate::blueprints::garage_mode(plan.id), &plan)
                .map_err(|_| IdentityError::Protocol)?;
            let snapshot = trial.snapshot().copied().unwrap_or_else(|| trial.initial_snapshot());
            let world = trial.take_world().ok_or(IdentityError::Protocol)?;
            let room = self.rooms.join_trial_world(world, game.ticket, player, plan, snapshot, health);
            identity_arena_control::ScenePhysicsHeartbeat::attach_trial_room(
                &mut game.physics_heartbeat, game.scene_id, room,
            );
            game.arena = Some(room);
        }
        if game.trial.as_ref().is_some_and(|trial| trial.needs_first_wave()) {
            let (targets, frames) = self.spawn_wave(game, 90)?;
            game.trial.as_mut().ok_or(IdentityError::Protocol)?.set_wave(targets);
            return Ok(frames.into_iter().map(encoded_response).collect());
        }
        let start_emp = game.trial.as_ref().is_some_and(|trial| {
            trial.emp_stage_needs_spawn()
        });
        if start_emp {
            let (guid, frames) = self.spawn_emp_stage_npc(game)?;
            game.trial.as_mut().ok_or(IdentityError::Protocol)?.set_emp_stage_npc(guid);
            return Ok(frames.into_iter().map(encoded_response).collect());
        }
        let start_melee = game.trial.as_ref().is_some_and(|trial| {
            trial.melee_stage_task() == Some(66) && trial.melee_stage_npc().is_none()
        });
        if start_melee {
            let (guid, frames) = self.spawn_melee_stage_npc(game, 66)?;
            game.trial.as_mut().ok_or(IdentityError::Protocol)?.set_melee_stage_npc(guid);
            return Ok(frames.into_iter().map(encoded_response).collect());
        }
        Ok(game.trial.as_mut().ok_or(IdentityError::Protocol)?
            .start_course_rings().into_iter().map(encoded_response).collect())
    }

    /// Stage-scoped telemetry, editor and typed client state messages.
    fn game_trial_message(
        &mut self,
        game: &mut GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        let player = game.player;
        let trial = game.trial.as_mut().ok_or(IdentityError::Protocol)?;
        trial
            .handle(player, message_id, payload)
            .map_err(|_| IdentityError::Protocol)?;
        if message_id != crate::client_gameplay::MSG_SYNC_CLIENT_PHYSICS {
            return Ok(Vec::new());
        }
        if let Some((pose, notify)) = trial.recover_fall() {
            let mut output = Vec::new();
            if let Some(room_id) = game.arena {
                let room = self.rooms.get_mut(room_id).ok_or(IdentityError::WrongPhase)?;
                let member = room.members.get_mut(&game.ticket).ok_or(IdentityError::WrongPhase)?;
                // A still-running side jet can carry the returned car straight
                // over the edge again. Use normal cancellation, not a refuel.
                let jets: Vec<_> = member.skills.iter()
                    .filter_map(|(&id, skill)| skill.is_active_jet().then_some(id))
                    .collect();
                member.snapshot = pose;
                member.beacon.clear();
                for block_guid in jets {
                    let cancel = crate::arena::combat::CombatRequest::Cancel { block_guid };
                    let result = crate::arena::combat::handle_request(
                        room, game.ticket, &self.config.combat, cancel,
                    ).map_err(|_| IdentityError::Protocol)?;
                    output.extend(result.owner.into_iter().map(encoded_response));
                    room.forces.retain(|_, force| {
                        force.owner != game.ticket || force.block_guid != block_guid
                    });
                }
                if let Some(pending) = self.pending_physics.get_mut(&room_id) {
                    pending.remove(&game.ticket);
                }
            }
            if notify {
                let guid = player.get() as u64;
                let full = crate::arena_messages::physics_full(guid, &pose);
                output.extend(Self::owner_return_frames(guid, &pose, full));
            }
            return Ok(output);
        }
        let mut frames = trial.advance_first_stage_area();
        frames.extend(trial.advance_course_ring());
        if trial.ring_completion_pending() {
            let first_pass = self.store.record_stage_completion(
                player,
                &crate::stages::StageRecord {
                    stage_id: trial.stage(),
                    category: crate::stages::TUTORIAL_STAGE_STAR,
                    stars: 1,
                },
            ).map_err(IdentityError::Store)?;
            frames.extend(trial.finish_ring_course(first_pass));
        }
        Ok(frames.into_iter().map(encoded_response).collect())
    }

    fn game_engine_version(
        game: &mut GameSession,
        payload: &[u8],
    ) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(game.phase, Phase::GameLoading | Phase::GameConnected) {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let version = input.u32()?;
        input.finish()?;
        game.engine_version = Some(version);
        Ok(Vec::new())
    }

    fn game_ntp(game: &GameSession, payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        if !matches!(game.phase, Phase::GameLoading | Phase::GameConnected) {
            return Err(IdentityError::WrongPhase);
        }
        let mut input = Reader::new(payload);
        let original = input.u64()?;
        input.finish()?;
        let mut output = fields::encode_u64(original);
        output.extend(fields::encode_u64(unix_millis()?));
        Ok(vec![response(221, output)?])
    }

    fn game_uelog(payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        input.string()?;
        input.string()?;
        input.finish()?;
        Ok(Vec::new())
    }

    /// Game1001 `s_client_error` and2002 `s_record_lobby_op` each carry one
    /// native string report. The report is strictly framed and then discarded:
    /// nothing is logged, stored, or turned into scene/task/reward state, and
    /// it is accepted while loading or connected because reports can arrive
    /// during scene initialization.
    fn game_string_report(payload: &[u8]) -> Result<Vec<ClearFrame>, IdentityError> {
        let mut input = Reader::new(payload);
        input.string()?;
        input.finish()?;
        Ok(Vec::new())
    }
}

fn quaternion_yaw(rotation: [f32; 4]) -> f32 {
    let [x, y, z, w] = rotation;
    (2.0 * (w * y + x * z)).atan2(1.0 - 2.0 * (y * y + z * z))
}


