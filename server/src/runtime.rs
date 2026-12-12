//! Runtime configuration for the three-channel local server.
//!
//! `serve` runs auth/login/game listeners from one JSON config; `create-player`
//! uses the same config to locate the SQLite store. No secrets are stored in the
//! config: it names the database path, ports and the advertised address the
//! original client is told to reconnect to.

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;

use crate::session::Channel;

/// Fixed, load-time server configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerConfig {
    /// Address the listeners bind to; must be a numeric IP.
    pub bind_ip: IpAddr,
    pub auth_port: u16,
    pub login_port: u16,
    pub game_port: u16,
    /// Optional read-only room-list HTTP port. `0` disables the listener.
    pub lobby_port: u16,
    /// Address handed to the client to reconnect to (native `string`).
    /// May be a FQDN such as an `nkbr` domain.
    pub advertised_ip: String,
    /// SQLite path, resolved relative to the config file's parent directory.
    pub db_path: PathBuf,
    /// Scene configuration, resolved relative to the server config directory.
    pub world_path: PathBuf,
    /// Recovered ownership catalog, resolved relative to the server config directory.
    pub catalog_path: PathBuf,
    /// Inert recovered starter tank preset, read once at startup.
    pub starter_blueprint_path: PathBuf,
    /// Recovered trial ids for the explicit all-cleared private-account policy.
    pub trial_catalog_path: PathBuf,
    /// Original weapon, fuel and action data, read once at startup.
    pub combat_catalog_path: PathBuf,
    /// Local players.sqlite account whose selected garage blueprint is used for
    /// autonomous bots. `0` disables the lookup and keeps the preset.
    pub bot_blueprint_account: u32,
    /// Garage mode in which the account's current vehicle selection is read.
    pub bot_blueprint_garage_mode: u32,
    /// Robots added while a room has no second human. `0` disables them.
    pub arena_bot_count: usize,
    /// Private-server robot horizontal combat distance and tolerance.
    pub arena_bot_preferred_distance: f32,
    pub arena_bot_distance_tolerance: f32,
    /// High-volume per-message Game diagnostics. Disabled by default so a
    /// redirected stdout log does not serialize every gameplay frame.
    pub log_game_messages: bool,
    /// Hero team collision id carried by the arena scene entry. Defaults to the
    /// recovered stage 1010 value; it is a team-collision slot, not a physics
    /// group.
    pub arena_collision_id: u32,
    /// Optional per-scene ground samples, resolved relative to the config
    /// directory. Absent keeps the previous single-plane robot floor.
    pub scene_ground_path: Option<PathBuf>,
    /// Optional per-scene triangle index, resolved relative to the config
    /// directory. Its bundles sit next to it, so the directory is the root.
    /// Absent keeps the embedded infinite-arena collision fixture.
    pub scene_triangles_path: Option<PathBuf>,
    pub login_group_id: u32,
    pub game_index: u32,
}

/// Config parse errors. Variants name the offending field only, never a value,
/// path, credential or any secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    InvalidType(&'static str),
    InvalidIp(&'static str),
    InvalidPort(&'static str),
    InvalidPath(&'static str),
    InvalidAdvertisedIp,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(field) => write!(formatter, "config field {field} is missing"),
            Self::InvalidType(field) => {
                write!(formatter, "config field {field} has the wrong type")
            }
            Self::InvalidIp(field) => write!(formatter, "config field {field} is not a numeric IP"),
            Self::InvalidPort(field) => {
                write!(formatter, "config field {field} is not a port in 1..=65535")
            }
            Self::InvalidPath(field) => {
                write!(formatter, "config field {field} is not a valid path")
            }
            Self::InvalidAdvertisedIp => {
                formatter.write_str("config field advertised_ip is empty or contains NUL")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

impl ServerConfig {
    /// Parses a config from a JSON value. `config_dir` is the directory that
    /// contains the config file; `db_path` is resolved relative to it.
    pub fn from_json(value: &Value, config_dir: &Path) -> Result<Self, ConfigError> {
        let bind_ip = parse_ip(field(value, "bind_ip")?, "bind_ip")?;
        let auth_port = parse_port(field(value, "auth_port")?, "auth_port")?;
        let login_port = parse_port(field(value, "login_port")?, "login_port")?;
        let game_port = parse_port(field(value, "game_port")?, "game_port")?;
        let lobby_port = optional_port(value, "lobby_port")?;
        if lobby_port > 0 && [auth_port, login_port, game_port].contains(&lobby_port) {
            return Err(ConfigError::InvalidPort("lobby_port"));
        }
        let advertised_ip = parse_advertised(field(value, "advertised_ip")?)?;
        let db_path = parse_path(field(value, "db_path")?, config_dir, "db_path")?;
        let world_path = parse_path(field(value, "world_path")?, config_dir, "world_path")?;
        let catalog_path = parse_path(field(value, "catalog_path")?, config_dir, "catalog_path")?;
        let starter_blueprint_path = parse_path(
            field(value, "starter_blueprint_path")?,
            config_dir,
            "starter_blueprint_path",
        )?;
        let trial_catalog_path = parse_path(
            field(value, "trial_catalog_path")?,
            config_dir,
            "trial_catalog_path",
        )?;
        let login_group_id = optional_u32(value, "login_group_id")?;
        let combat_catalog_path = parse_path(
            field(value, "combat_catalog_path")?,
            config_dir,
            "combat_catalog_path",
        )?;
        let bot_blueprint_account = optional_u32_or(
            value,
            "bot_blueprint_account",
            crate::arena_bot_runtime::BOT_ACCOUNT_123_NUMBER,
        )?;
        let bot_blueprint_garage_mode = optional_u32_or(
            value,
            "bot_blueprint_garage_mode",
            crate::arena::STARTER_GARAGE_MODE,
        )?;
        let arena_bot_count = optional_u32_or(value, "arena_bot_count", 2)?.min(5) as usize;
        let arena_bot_preferred_distance =
            optional_distance(value, "arena_bot_preferred_distance", 160.0)?;
        let arena_bot_distance_tolerance =
            optional_distance(value, "arena_bot_distance_tolerance", 40.0)?;
        let log_game_messages = optional_bool(value, "log_game_messages", false)?;
        if arena_bot_distance_tolerance > arena_bot_preferred_distance
            || !(arena_bot_preferred_distance + arena_bot_distance_tolerance).is_finite()
        {
            return Err(ConfigError::InvalidType("arena_bot_distance_tolerance"));
        }
        let arena_collision_id = optional_u32_or(
            value,
            "arena_collision_id",
            crate::world::DEFAULT_ARENA_COLLISION_ID,
        )?;
        let scene_ground_path = optional_path(value, "scene_ground_path", config_dir)?;
        let scene_triangles_path = optional_path(value, "scene_triangles_path", config_dir)?;
        let game_index = optional_u32(value, "game_index")?;
        Ok(Self {
            bind_ip,
            auth_port,
            login_port,
            game_port,
            lobby_port,
            advertised_ip,
            db_path,
            world_path,
            catalog_path,
            starter_blueprint_path,
            trial_catalog_path,
            combat_catalog_path,
            bot_blueprint_account,
            bot_blueprint_garage_mode,
            arena_bot_count,
            arena_bot_preferred_distance,
            arena_bot_distance_tolerance,
            log_game_messages,
            arena_collision_id,
            scene_ground_path,
            scene_triangles_path,
            login_group_id,
            game_index,
        })
    }
}

fn optional_distance(value: &Value, name: &'static str, default: f32) -> Result<f32, ConfigError> {
    match value.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_f64()
            .filter(|n| *n >= 0.0)
            .map(|n| n as f32)
            .filter(|n| n.is_finite() && *n >= 0.0)
            .ok_or(ConfigError::InvalidType(name)),
    }
}

fn field<'a>(value: &'a Value, name: &'static str) -> Result<&'a Value, ConfigError> {
    value.get(name).ok_or(ConfigError::Missing(name))
}

fn parse_ip(value: &Value, name: &'static str) -> Result<IpAddr, ConfigError> {
    let text = value.as_str().ok_or(ConfigError::InvalidType(name))?;
    IpAddr::from_str(text).map_err(|_| ConfigError::InvalidIp(name))
}

fn parse_port(value: &Value, name: &'static str) -> Result<u16, ConfigError> {
    let raw = value.as_u64().ok_or(ConfigError::InvalidType(name))?;
    if !(1..=u64::from(u16::MAX)).contains(&raw) {
        return Err(ConfigError::InvalidPort(name));
    }
    Ok(raw as u16)
}

/// `0` (or an absent field) disables the optional listener.
fn optional_port(value: &Value, name: &'static str) -> Result<u16, ConfigError> {
    match value.get(name) {
        None => Ok(0),
        Some(field) => {
            let raw = field.as_u64().ok_or(ConfigError::InvalidType(name))?;
            if raw > u64::from(u16::MAX) {
                return Err(ConfigError::InvalidPort(name));
            }
            Ok(raw as u16)
        }
    }
}

fn parse_advertised(value: &Value) -> Result<String, ConfigError> {
    let text = value
        .as_str()
        .ok_or(ConfigError::InvalidType("advertised_ip"))?;
    if text.is_empty() || text.as_bytes().contains(&0) {
        return Err(ConfigError::InvalidAdvertisedIp);
    }
    Ok(text.to_owned())
}

fn parse_path(
    value: &Value,
    config_dir: &Path,
    name: &'static str,
) -> Result<PathBuf, ConfigError> {
    let text = value.as_str().ok_or(ConfigError::InvalidType(name))?;
    if text.is_empty() || text.as_bytes().contains(&0) {
        return Err(ConfigError::InvalidPath(name));
    }
    let candidate = PathBuf::from(text);
    Ok(if candidate.is_absolute() {
        candidate
    } else {
        config_dir.join(candidate)
    })
}

fn optional_u32(value: &Value, name: &'static str) -> Result<u32, ConfigError> {
    optional_u32_or(value, name, 1)
}

fn optional_path(
    value: &Value,
    name: &'static str,
    config_dir: &Path,
) -> Result<Option<PathBuf>, ConfigError> {
    match value.get(name) {
        None => Ok(None),
        Some(field) => parse_path(field, config_dir, name).map(Some),
    }
}

fn optional_u32_or(value: &Value, name: &'static str, default: u32) -> Result<u32, ConfigError> {
    match value.get(name) {
        None => Ok(default),
        Some(field) => {
            let raw = field.as_u64().ok_or(ConfigError::InvalidType(name))?;
            u32::try_from(raw).map_err(|_| ConfigError::InvalidType(name))
        }
    }
}

fn optional_bool(value: &Value, name: &'static str, default: bool) -> Result<bool, ConfigError> {
    match value.get(name) {
        None => Ok(default),
        Some(field) => field.as_bool().ok_or(ConfigError::InvalidType(name)),
    }
}

/// Runtime failures. Messages are fixed text and never carry a seed, payload,
/// credential, ticket or account identifier.
#[derive(Debug)]
pub enum RuntimeError {
    Config(ConfigError),
    EmbeddedNotLoopback,
    EmbeddedIdentityMismatch,
    Io(std::io::Error),
    Store(crate::players::PlayerStoreError),
    StoreInitialize(crate::players::PlayerStoreError),
    Transport(crate::transport::TransportError),
    Wire(crate::wire::WireError),
    Identity(crate::identity::IdentityError),
    Social(crate::social::SocialError),
    GiftCatalog(crate::shop_gifts::GiftCatalogError),
    Ground(crate::scene_ground::GroundError),
    Triangles(crate::scene_triangles::SceneTriangleError),
    #[cfg(not(feature = "embedded-arena-geometry"))]
    ExternalArenaGeometryRequired,
    World(crate::world::WorldError),
    PairingOutputExists,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(formatter, "config error: {error}"),
            Self::EmbeddedNotLoopback => {
                formatter.write_str("embedded server requires 127.0.0.1 loopback configuration")
            }
            Self::EmbeddedIdentityMismatch => formatter
                .write_str("embedded identity file does not match the private player database"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            // These inner errors have fixed, field-free Display text.
            Self::Store(error) => write!(formatter, "player store error: {error}"),
            Self::StoreInitialize(error) => write!(formatter, "store_initialize: {error}"),
            Self::Transport(error) => write!(formatter, "transport error: {error}"),
            Self::Wire(error) => write!(formatter, "wire error: {error}"),
            Self::Identity(error) => write!(formatter, "identity error: {error}"),
            Self::Social(error) => write!(formatter, "social error: {error}"),
            Self::GiftCatalog(error) => write!(formatter, "{error}"),
            Self::Ground(error) => write!(formatter, "scene ground error: {error}"),
            Self::Triangles(error) => write!(formatter, "scene triangle error: {error}"),
            #[cfg(not(feature = "embedded-arena-geometry"))]
            Self::ExternalArenaGeometryRequired => formatter
                .write_str("external geometry requires scene_triangles_path with infinite-arena scene group 224"),
            Self::World(error) => write!(formatter, "world error: {error}"),
            Self::PairingOutputExists => formatter.write_str("pairing output file already exists"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<ConfigError> for RuntimeError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}
impl From<std::io::Error> for RuntimeError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<crate::players::PlayerStoreError> for RuntimeError {
    fn from(error: crate::players::PlayerStoreError) -> Self {
        Self::Store(error)
    }
}
impl From<crate::transport::TransportError> for RuntimeError {
    fn from(error: crate::transport::TransportError) -> Self {
        Self::Transport(error)
    }
}
impl From<crate::wire::WireError> for RuntimeError {
    fn from(error: crate::wire::WireError) -> Self {
        Self::Wire(error)
    }
}
impl From<crate::identity::IdentityError> for RuntimeError {
    fn from(error: crate::identity::IdentityError) -> Self {
        Self::Identity(error)
    }
}
impl From<crate::social::SocialError> for RuntimeError {
    fn from(error: crate::social::SocialError) -> Self {
        Self::Social(error)
    }
}
impl From<crate::scene_ground::GroundError> for RuntimeError {
    fn from(error: crate::scene_ground::GroundError) -> Self {
        Self::Ground(error)
    }
}
impl From<crate::scene_triangles::SceneTriangleError> for RuntimeError {
    fn from(error: crate::scene_triangles::SceneTriangleError) -> Self {
        Self::Triangles(error)
    }
}
impl From<crate::world::WorldError> for RuntimeError {
    fn from(error: crate::world::WorldError) -> Self {
        Self::World(error)
    }
}

/// Creates one persisted local player and writes its pairing JSON.
///
/// The pairing file is reserved with `create_new` before the player row exists,
/// so an existing file is never overwritten. If the player insert fails, the
/// empty file we just created is removed and no credential is printed.
pub fn create_player(
    config_path: &Path,
    name: &str,
    pairing_output: &Path,
) -> Result<(), RuntimeError> {
    let config = load_config(config_path)?;
    if let Some(parent) = config.db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut output = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(pairing_output)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(RuntimeError::PairingOutputExists);
        }
        Err(error) => return Err(RuntimeError::Io(error)),
    };

    let store = match crate::players::PlayerStore::open(&config.db_path) {
        Ok(store) => store,
        Err(error) => {
            drop(output);
            let _ = std::fs::remove_file(pairing_output);
            return Err(RuntimeError::Store(error));
        }
    };
    let (id, credential) = match store.create_player(name) {
        Ok(pair) => pair,
        Err(error) => {
            drop(output);
            let _ = std::fs::remove_file(pairing_output);
            return Err(RuntimeError::Store(error));
        }
    };

    let mut credential_hex = String::with_capacity(64);
    for byte in credential.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(credential_hex, "{byte:02x}");
    }
    let document = serde_json::json!({
        "local_player_id": id.get(),
        "local_credential": credential_hex,
        // Pairing metadata for multi-server safety: the client only sends this
        // credential to an endpoint matching these values. Not part of the
        // wire auth_info (which stays strictly two fields).
        "server_host": config.advertised_ip,
        "auth_port": config.auth_port,
    });
    let serialized = serde_json::to_vec_pretty(&document)
        .map_err(|_| RuntimeError::Io(std::io::Error::other("pairing JSON encode failed")))?;
    if let Err(error) = std::io::Write::write_all(&mut output, &serialized) {
        drop(output);
        let _ = std::fs::remove_file(pairing_output);
        return Err(RuntimeError::Io(error));
    }

    println!(
        "created player; pairing written to {}",
        pairing_output.display()
    );
    Ok(())
}

#[derive(Deserialize)]
struct SeedAccountsInput {
    accounts: Vec<SeedAccountEntry>,
}

#[derive(Deserialize)]
struct SeedAccountEntry {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct ExportAccountProfileInput {
    email: String,
    password: String,
    server_id: i64,
    server_host: String,
    auth_port: u16,
}

fn parse_json_input<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, RuntimeError> {
    let text = std::fs::read_to_string(path)?;
    serde_json::from_str(&text).map_err(|_| {
        RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "input is not valid JSON",
        ))
    })
}

pub fn seed_accounts(config_path: &Path, input_path: &Path) -> Result<(), RuntimeError> {
    let config = load_config(config_path)?;
    let input: SeedAccountsInput = parse_json_input(input_path)?;
    let mut store = crate::players::PlayerStore::open(&config.db_path)?;
    let created_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| {
            RuntimeError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                "system clock error",
            ))
        })?
        .as_secs();
    let accounts: Vec<(&str, &str)> = input
        .accounts
        .iter()
        .map(|entry| (entry.email.as_str(), entry.password.as_str()))
        .collect();
    let seeded = store.seed_accounts(&accounts, created_at)?;
    println!("seeded {seeded} accounts");
    Ok(())
}

pub fn export_account_profile(
    config_path: &Path,
    input_path: &Path,
    output_path: &Path,
) -> Result<(), RuntimeError> {
    let config = load_config(config_path)?;
    let input: ExportAccountProfileInput = parse_json_input(input_path)?;
    if input.server_id >= 0 {
        return Err(RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server_id must be negative",
        )));
    }
    if input.server_host != config.advertised_ip || input.auth_port != config.auth_port {
        return Err(RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server endpoint mismatch",
        )));
    }
    let store = crate::players::PlayerStore::open(&config.db_path)?;
    let player = store.login_account(&input.email, &input.password)?;
    let credential = store.player_credential(player.id)?;

    let mut credential_hex = String::with_capacity(64);
    for byte in credential.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(credential_hex, "{byte:02x}");
    }
    let document = serde_json::json!({
        "server_id": input.server_id,
        "server_host": config.advertised_ip,
        "auth_port": config.auth_port,
        "source": "external",
        "local_player_id": player.id.get(),
        "local_credential": credential_hex,
    });
    let serialized = serde_json::to_vec_pretty(&document)
        .map_err(|_| RuntimeError::Io(std::io::Error::other("profile JSON encode failed")))?;

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = match options.open(output_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(RuntimeError::PairingOutputExists);
        }
        Err(error) => return Err(RuntimeError::Io(error)),
    };
    std::io::Write::write_all(&mut output, &serialized)?;
    output.sync_all()?;

    println!("exported account profile to {}", output_path.display());
    Ok(())
}

fn load_config(config_path: &Path) -> Result<ServerConfig, RuntimeError> {
    let text = std::fs::read_to_string(config_path)?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "config is not valid JSON",
        ))
    })?;
    let config_dir = config_path
        .parent()
        .ok_or(RuntimeError::Config(ConfigError::InvalidPath("config")))?;
    Ok(ServerConfig::from_json(&value, config_dir)?)
}

fn identity_config(
    config: &ServerConfig,
    starter_blueprint: crate::trial_messages::StaticBlueprintData,
    private_trials: crate::stages::PrivateTrialCatalog,
    combat: crate::arena::combat::CombatCatalog,
) -> crate::identity::IdentityConfig {
    crate::identity::IdentityConfig {
        login_group_id: config.login_group_id,
        login_ip: config.advertised_ip.clone(),
        login_port: u32::from(config.login_port),
        game_index: config.game_index,
        gateway_ip: config.advertised_ip.clone(),
        gateway_port: i32::from(config.game_port),
        starter_blueprint,
        private_trials,
        combat,
        arena_collision_id: config.arena_collision_id,
    }
}

/// Starts the three-channel server and returns after all listeners are bound.
pub fn start(config_path: &Path) -> Result<(), RuntimeError> {
    start_inner(config_path, None).map(drop)
}

/// Access to the already-started loopback game for in-process administration.
pub struct EmbeddedGame {
    pub(crate) core: std::sync::Arc<std::sync::Mutex<crate::identity::IdentityCore>>,
    pub(crate) config_path: PathBuf,
}

/// Starts a loopback-only server and ensures a durable local identity file.
///
/// The credential is generated by the OS random source on first launch and is
/// never embedded in the APK or printed. An existing profile is never
/// replaced: a mismatch stops startup for explicit recovery.
pub fn start_embedded(config_path: &Path, profile_path: &Path) -> Result<(), RuntimeError> {
    start_embedded_game(config_path, profile_path).map(drop)
}

/// Start the loopback game and retain the SQLite-owning instance for local management.
pub fn start_embedded_game(
    config_path: &Path,
    profile_path: &Path,
) -> Result<EmbeddedGame, RuntimeError> {
    #[cfg(target_os = "android")]
    if profile_path
        .parent()
        .is_some_and(|dir| dir.join("local-diagnostics.enable").is_file())
    {
        crate::sqlite_diagnostics::enable();
    }
    let absolute_path = std::path::absolute(config_path)?;
    let core = start_inner(config_path, Some(profile_path))?;
    Ok(EmbeddedGame { core, config_path: absolute_path })
}

/// Runs the three-channel server until the process is interrupted.
pub fn serve(config_path: &Path) -> Result<(), RuntimeError> {
    start(config_path)?;
    park_forever();
    Ok(())
}

/// Runs the embedded server until the process is interrupted.
pub fn serve_embedded(config_path: &Path, profile_path: &Path) -> Result<(), RuntimeError> {
    start_embedded(config_path, profile_path)?;
    park_forever();
    Ok(())
}

fn park_forever() {
    loop {
        std::thread::park();
    }
}

fn start_inner(
    config_path: &Path,
    profile_path: Option<&Path>,
) -> Result<std::sync::Arc<std::sync::Mutex<crate::identity::IdentityCore>>, RuntimeError> {
    let config = load_config(config_path)?;
    if profile_path.is_some()
        && (!config.bind_ip.is_loopback() || config.advertised_ip != "127.0.0.1")
    {
        return Err(RuntimeError::EmbeddedNotLoopback);
    }
    let catalog_data = std::fs::read(&config.catalog_path)?;
    let catalog =
        crate::catalog::Catalog::from_recovered_contract(&catalog_data).map_err(|_| {
            RuntimeError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "catalog is not a valid recovered contract",
            ))
        })?;
    let shop_gifts =
        crate::shop_gifts::ShopGiftCatalog::bundled().map_err(RuntimeError::GiftCatalog)?;
    shop_gifts
        .validate_against(&catalog)
        .map_err(RuntimeError::GiftCatalog)?;
    let starter_data = std::fs::read(&config.starter_blueprint_path)?;
    let starter_blueprint =
        crate::arena::starter_from_recovered_preset(&starter_data).map_err(|_| {
            RuntimeError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "starter preset is not valid JSON",
            ))
        })?;
    let trial_data = std::fs::read(&config.trial_catalog_path)?;
    let private_trials = crate::stages::PrivateTrialCatalog::from_recovered_contract(&trial_data)
        .map_err(|_| {
        RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "trial catalog is not a valid recovered contract",
        ))
    })?;
    let combat_data = std::fs::read(&config.combat_catalog_path)?;
    let combat = crate::arena::combat::CombatCatalog::from_recovered_contract(&combat_data)
        .map_err(|error| {
            RuntimeError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid combat catalog: {error}"),
            ))
        })?;
    let world_data = std::fs::read(&config.world_path)?;
    let world_value: Value = serde_json::from_slice(&world_data).map_err(|_| {
        RuntimeError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "world config is not valid JSON",
        ))
    })?;
    let world = crate::world::World::new(crate::world::SceneConfig::from_json(&world_value)?);
    // Ground data is explicit: a missing path is announced once at startup
    // instead of silently leaving every scene on one invented plane.
    let scene_ground = match &config.scene_ground_path {
        Some(path) => {
            let ground = crate::scene_ground::SceneGroundIndex::from_json(&std::fs::read(path)?)?;
            eprintln!(
                "scene ground profiles: {} scene groups, {} sampled cells",
                ground.scene_groups().count(),
                ground.cell_count()
            );
            ground
        }
        None => {
            eprintln!(
                "scene ground profiles: scene_ground_path is not configured; robots keep the scene entrance plane"
            );
            crate::scene_ground::SceneGroundIndex::empty()
        }
    };
    let scene_triangles = match &config.scene_triangles_path {
        Some(path) => {
            let index =
                crate::scene_triangles::SceneTriangleIndex::from_json(&std::fs::read(path)?)?;
            eprintln!(
                "scene triangles: {} scene meshes, {} scene groups, {} unavailable",
                index.scene_count(),
                index.groups().count(),
                index.missing().len()
            );
            let root = path.parent().unwrap_or_else(|| std::path::Path::new("."));
            Some(crate::scene_triangles::SceneGeometryCache::new(
                std::sync::Arc::new(index),
                root,
            ))
        }
        None => {
            #[cfg(feature = "embedded-arena-geometry")]
            eprintln!(
                "scene triangles: scene_triangles_path is not configured; every room keeps the infinite-arena collision fixture"
            );
            None
        }
    };
    #[cfg(not(feature = "embedded-arena-geometry"))]
    let mut scene_triangles = scene_triangles;
    #[cfg(not(feature = "embedded-arena-geometry"))]
    let fallback_geometry = scene_triangles
        .as_mut()
        .ok_or(RuntimeError::ExternalArenaGeometryRequired)?
        .acquire(224)?
        .ok_or(RuntimeError::ExternalArenaGeometryRequired)?;
    if let Some(parent) = config.db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(target_os = "android")]
    if profile_path.is_some() {
        crate::sqlite_android_path::keep_existing_database_path(&config.db_path)?;
    }
    let store = crate::players::PlayerStore::open(&config.db_path)
        .map_err(RuntimeError::StoreInitialize)?;
    if let Some(profile_path) = profile_path {
        ensure_local_identity(&store, &config, profile_path)?;
    }
    let lobby = crate::lobby_rooms::LobbyStore::open(&config.db_path)?;
    lobby.reset_runtime_state()?;
    let social = crate::social::SocialHub::new(crate::social::SocialStore::open(&config.db_path)?);
    let identity_config = identity_config(&config, starter_blueprint, private_trials, combat);
    #[cfg(feature = "embedded-arena-geometry")]
    let core = crate::identity::IdentityCore::new(store, identity_config, world, catalog);
    #[cfg(not(feature = "embedded-arena-geometry"))]
    let core = crate::identity::IdentityCore::new_with_arena_geometry(
        store,
        identity_config,
        world,
        catalog,
        fallback_geometry,
    );
    let mut core = core.with_shop_gifts(shop_gifts)
    .with_social(social)
    .with_client_db(&config.db_path)
    .with_arena_bots(
        config.bot_blueprint_account,
        config.bot_blueprint_garage_mode,
        config.arena_bot_count,
    )
    .with_lobby(lobby)
    .with_native_physics_qa(
        config.bind_ip.is_loopback()
            && config
                .advertised_ip
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback()),
    )
    .with_bot_distance(
        config.arena_bot_preferred_distance,
        config.arena_bot_distance_tolerance,
    )
    .with_scene_ground(scene_ground);
    if let Some(scene_triangles) = scene_triangles {
        core = core.with_scene_triangles(scene_triangles);
    }
    if let Some(dir) = config_path.parent().filter(|_| profile_path.is_some()) {
        let live = match open_embedded_live(dir) {
            Ok(live) => live,
            Err(error) => {
                eprintln!("embedded live administration is unavailable: {:?}", error.kind());
                crate::live_snapshot::LiveState::disabled()
            }
        };
        core = core.with_live_state(live);
    }
    core.ensure_configured_social_lobby()?;
    eprintln!("group chat: {}", core.group_chat_status());
    let shared = std::sync::Arc::new(std::sync::Mutex::new(core));

    spawn_listener(&config, Channel::Auth, config.auth_port, shared.clone())?;
    spawn_listener(&config, Channel::Login, config.login_port, shared.clone())?;
    spawn_listener(&config, Channel::Game, config.game_port, shared.clone())?;
    spawn_lobby_http(&config, profile_path.is_some())?;
    if profile_path.is_none() && config.lobby_port != 0 {
        if let Err(error) = crate::lan_discovery::start(&config) {
            eprintln!("LAN discovery unavailable: {error}");
        }
    }
    // One shared room clock drives infinite-arena rules and their robots.
    spawn_arena_ticker(shared.clone());

    Ok(shared)
}

pub(crate) fn open_embedded_live(
    config_dir: &Path,
) -> std::io::Result<crate::live_snapshot::LiveState> {
    let dir = std::path::absolute(crate::live_snapshot::embedded_live_directory(config_dir))?;
    std::fs::create_dir_all(&dir)?;
    crate::live_snapshot::LiveState::at(dir)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

fn ensure_local_identity(
    store: &crate::players::PlayerStore,
    config: &ServerConfig,
    profile_path: &Path,
) -> Result<(), RuntimeError> {
    if profile_path.exists() {
        let (id, credential) = read_local_identity(profile_path, config)
            .ok_or(RuntimeError::EmbeddedIdentityMismatch)?;
        store
            .authenticate(id, &credential)
            .map_err(|error| match error {
                crate::players::PlayerStoreError::InvalidCredential
                | crate::players::PlayerStoreError::PlayerDisabled => {
                    RuntimeError::EmbeddedIdentityMismatch
                }
                other => RuntimeError::Store(other),
            })?;
        return Ok(());
    }
    let legacy_path = profile_path.with_file_name("local-profile.json");
    if legacy_path.exists()
        && let Some((id, credential)) = read_local_identity(&legacy_path, config)
    {
        match store.authenticate(id, &credential) {
            Ok(_) => return write_local_identity(profile_path, config, id, &credential),
            Err(crate::players::PlayerStoreError::InvalidCredential) => {}
            Err(crate::players::PlayerStoreError::PlayerDisabled) => {
                return Err(RuntimeError::EmbeddedIdentityMismatch);
            }
            Err(error) => return Err(error.into()),
        }
    }
    if store.player_counts()?.0 != 0 {
        return Err(RuntimeError::EmbeddedIdentityMismatch);
    }
    let (id, credential) = store.create_player("本地玩家")?;
    write_local_identity(profile_path, config, id, &credential)
}

fn read_local_identity(
    profile_path: &Path,
    config: &ServerConfig,
) -> Option<(crate::players::PlayerId, crate::players::PlayerCredential)> {
    let value: Value = serde_json::from_slice(&std::fs::read(profile_path).ok()?).ok()?;
    let object = value.as_object()?;
    if object.get("server_host")?.as_str()? != config.advertised_ip.as_str()
        || object.get("auth_port")?.as_u64()? != u64::from(config.auth_port)
    {
        return None;
    }
    let id = object
        .get("local_player_id")?
        .as_i64()
        .filter(|id| *id > 0)?;
    let hex = object.get("local_credential")?.as_str()?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (target, pair) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
        *target = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
    }
    Some((
        crate::players::PlayerId::from_i64(id),
        crate::players::PlayerCredential::from_bytes(bytes),
    ))
}

fn write_local_identity(
    profile_path: &Path,
    config: &ServerConfig,
    id: crate::players::PlayerId,
    credential: &crate::players::PlayerCredential,
) -> Result<(), RuntimeError> {
    let mut credential_hex = String::with_capacity(64);
    for byte in credential.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(credential_hex, "{byte:02x}");
    }
    let document = serde_json::json!({
        "local_player_id": id.get(),
        "local_credential": credential_hex,
        "server_host": config.advertised_ip,
        "auth_port": config.auth_port,
    });
    let serialized = serde_json::to_vec_pretty(&document)
        .map_err(|_| RuntimeError::Io(std::io::Error::other("identity JSON encode failed")))?;
    if let Some(parent) = profile_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = profile_path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(&temporary)?;
    std::io::Write::write_all(&mut output, &serialized)?;
    output.sync_all()?;
    drop(output);
    #[cfg(windows)]
    if profile_path.exists() {
        std::fs::remove_file(profile_path)?;
    }
    std::fs::rename(temporary, profile_path)?;
    Ok(())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Private-server room driver: periodic 1601, auto revive and the settle that
/// fires when the countdown reaches zero.
fn spawn_arena_ticker(shared: std::sync::Arc<std::sync::Mutex<crate::identity::IdentityCore>>) {
    std::thread::spawn(move || {
        let interval = std::time::Duration::from_secs_f32(crate::arena::BOT_TICK_SECONDS);
        loop {
            let started = std::time::Instant::now();
            let Ok(mut core) = shared.lock() else {
                // A poisoned core means another thread panicked; stop ticking.
                return;
            };
            if let Err(error) = core.tick_arena_rooms() {
                eprintln!("arena tick skipped: {error}");
            }
            drop(core);
            std::thread::sleep(interval.saturating_sub(started.elapsed()));
        }
    });
}

/// Loopback port owned by the app-private admin listener on Android.
const EMBEDDED_ADMIN_PORT: u16 = 59114;

/// Starts the read-only room-list HTTP listener when `lobby_port` is enabled.
///
/// `start_embedded` runs before the Android admin listener, and that listener
/// already publishes an identical `/api/lobby/rooms` on `EMBEDDED_ADMIN_PORT`.
/// The embedded path therefore leaves exactly that port to the admin API so the
/// two listeners never fight over it; every other port is served here.
fn spawn_lobby_http(config: &ServerConfig, embedded: bool) -> Result<(), RuntimeError> {
    if config.lobby_port == 0 {
        return Ok(());
    }
    if embedded && config.lobby_port == EMBEDDED_ADMIN_PORT {
        return Ok(());
    }
    match crate::lobby_http::spawn(config.bind_ip, config.lobby_port, &config.db_path) {
        Ok(()) => Ok(()),
        Err(error) => Err(RuntimeError::Io(error)),
    }
}

use crate::connection_budget;

fn spawn_listener(
    config: &ServerConfig,
    channel: Channel,
    port: u16,
    shared: std::sync::Arc<std::sync::Mutex<crate::identity::IdentityCore>>,
) -> Result<(), RuntimeError> {
    let listener = std::net::TcpListener::bind((config.bind_ip, port))?;
    let log_game_messages = config.log_game_messages;
    let limits = connection_budget::ListenerBudget::default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let Ok(peer) = stream.peer_addr() else { continue };
                    let Some(lease) = limits.acquire(peer.ip()) else { continue };
                    let shared = shared.clone();
                    if let Err(error) = std::thread::Builder::new().spawn(move || {
                        let _lease = lease;
                        if let Err(error) =
                            serve_connection(stream, channel, shared, log_game_messages)
                        {
                            // Safe metadata only: channel, decrypted message id,
                            // and the error's fixed text (never body/seed/ticket).
                            eprintln!("connection closed: {error}");
                        }
                    }) {
                        eprintln!("connection worker unavailable: {error}");
                    }
                }
                Err(_) => eprintln!("accept failed"),
            }
        }
    });
    Ok(())
}

/// Connection failure carrying the channel and the last decoded message id.
/// `Display` prints only that safe metadata plus the cause's fixed text.
struct ConnectionError {
    channel: Channel,
    message_id: Option<u16>,
    cause: RuntimeError,
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.message_id {
            Some(id) => write!(
                formatter,
                "channel={:?} messageId={id} error={}",
                self.channel, self.cause
            ),
            None => write!(formatter, "channel={:?} error={}", self.channel, self.cause),
        }
    }
}

fn serve_connection(
    mut stream: std::net::TcpStream,
    channel: Channel,
    shared: std::sync::Arc<std::sync::Mutex<crate::identity::IdentityCore>>,
    log_game_messages: bool,
) -> Result<(), ConnectionError> {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_GAME_TRACE_CONNECTION: AtomicU64 = AtomicU64::new(1);
    let trace_connection = (log_game_messages && channel == Channel::Game)
        .then(|| NEXT_GAME_TRACE_CONNECTION.fetch_add(1, Ordering::Relaxed));

    let context = |message_id: Option<u16>, cause: RuntimeError| ConnectionError {
        channel,
        message_id,
        cause,
    };

    let peer_ip = stream
        .peer_addr()
        .map_err(|error| context(None, error.into()))?
        .ip();

    use std::time::Duration;
    stream.set_nodelay(true)
        .and_then(|_| stream.set_read_timeout(Some(Duration::from_secs(20))))
        .and_then(|_| stream.set_write_timeout(Some(Duration::from_secs(10))))
        .map_err(|error| context(None, error.into()))?;

    let seed = crate::transport::generate_seed().map_err(|error| context(None, error.into()))?;
    let transport = crate::transport::Transport::new(channel, &seed)
        .map_err(|error| context(None, error.into()))?;
    let seed_frame = transport
        .seed_frame()
        .map_err(|error| context(None, error.into()))?;
    let seed_encoded = crate::wire::encode_clear_frame(&seed_frame)
        .map_err(|error| context(None, error.into()))?;
    stream
        .write_all(&seed_encoded)
        .map_err(|error| context(None, error.into()))?;
    println!("connection opened: channel={channel:?}");

    let mut connection = crate::identity::ConnectionState::new(channel);
    // Plumb the accepted socket address into the login/session state so the
    // account, IP and device gates never trust a client-declared address.
    connection.set_peer_ip(peer_ip);
    let outbox = connection.outbox();
    let writer_outbox = std::sync::Arc::clone(&outbox);
    let mut writer_stream = stream
        .try_clone()
        .map_err(|error| context(None, error.into()))?;
    let (mut send, mut receive) = transport.split();
    let writer = std::thread::spawn(move || {
        let result = (|| -> Result<(), RuntimeError> {
            let mut emitters = std::collections::BTreeMap::new();
            let mut next_emitter = 0;
            let mut frames = Vec::with_capacity(32);
            let mut encoded = Vec::with_capacity(4096);
            while writer_outbox.batch(&mut frames) {
                encoded.clear();
                for frame in &frames {
                    send.append_encrypted(&mut encoded, frame.sequence, &frame.body)?;
                }
                writer_stream.write_all(&encoded)?;
                if let Some(connection) = trace_connection {
                    for frame in &frames {
                        trace_game_send(connection, frame, &mut emitters, &mut next_emitter);
                    }
                }
            }
            Ok(())
        })();
        writer_outbox.close();
        let _ = writer_stream.shutdown(std::net::Shutdown::Both);
        result
    });

    let result = (|| -> Result<(), ConnectionError> {
        let mut decoder = crate::session::StreamDecoder::new();
        let mut chunk = [0u8; 4096];
        let mut last_pose_trace: Option<std::time::Instant> = None;
        let mut inbound = connection_budget::Inbound::new(channel == Channel::Game);
        let mut first_frame = true;
        let opened = std::time::Instant::now();
        loop {
            let read = stream
                .read(&mut chunk)
                .map_err(|error| context(None, error.into()))?;
            if read == 0 {
                decoder
                    .finish()
                    .map_err(|error| context(None, error.into()))?;
                return Ok(());
            }
            if first_frame && opened.elapsed() > Duration::from_secs(20) {
                return Err(context(None, std::io::Error::from(std::io::ErrorKind::TimedOut).into()));
            }
            decoder.push(&chunk[..read]);
            while let Some(mut frame) = decoder
                .next_frame()
                .map_err(|error| context(None, error.into()))?
            {
                if !inbound.accept(frame.body.len()) {
                    return Err(context(None, std::io::Error::other("inbound budget exceeded").into()));
                }
                if first_frame {
                    first_frame = false;
                    stream.set_read_timeout(Some(Duration::from_secs(180)))
                        .map_err(|error| context(None, error.into()))?;
                }
                receive.decrypt_frame(&mut frame);
                let message = crate::wire::decode_message_id(&frame.body);
                let message_id = message.map(|(id, _)| id);
                if let (Some(connection), Some((id, offset))) = (trace_connection, message) {
                    let sampled_pose = id == 1028
                        && last_pose_trace
                            .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(1));
                    if sampled_pose
                        || game_message_id_to_log(log_game_messages, channel, Some(id)).is_some()
                    {
                        trace_game_frame("received", id, frame.sequence, connection, 0);
                        let body = &frame.body[offset..];
                        if sampled_pose {
                            last_pose_trace = Some(std::time::Instant::now());
                            trace_physics_counter(connection, 1028, body);
                        } else if id == 1029 {
                            trace_client_sync_flag("received", connection, body, 8);
                            if let Some(client_frame) = body.get(4..) {
                                trace_physics_counter(connection, 1029, client_frame);
                            }
                            trace_client_wheels(connection, body);
                        } else if id == 1025 {
                            trace_client_input_axes(connection, body);
                        }
                    }
                }
                let close_after_auth_done = {
                    let mut core = shared.lock().map_err(|_| {
                        context(
                            message_id,
                            RuntimeError::Io(std::io::Error::other("identity core lock poisoned")),
                        )
                    })?;
                    let mut replies = core
                        .handle_frame(&mut connection, &frame)
                        .map_err(|error| context(message_id, error.into()))?;
                    if channel == Channel::Auth && message_id == Some(200) {
                        replies.insert(
                            0,
                            client_ip_frame(peer_ip).map_err(|_| {
                                context(message_id, crate::identity::IdentityError::Protocol.into())
                            })?,
                        );
                    }
                    let close = channel == Channel::Auth
                        && replies.iter().any(|reply| {
                            crate::wire::decode_message_id(&reply.body) == Some((222, 1))
                        });
                    // Saved numbering and every enqueue, including Game1/12 and
                    // room broadcasts, share this identity critical section.
                    outbox.extend(replies);
                    close
                };
                if let Some(
                    id @ (1 | 4 | 12 | 14 | 200 | 204 | 222 | 1040 | 1841 | 1845 | 1847 | 4662
                    | 5665),
                ) = message_id
                {
                    println!("message accepted: channel={channel:?} messageId={id}");
                }
                if channel == Channel::Game && message_id == Some(4) {
                    println!("scene ready: channel=Game messageId=4");
                }
                if close_after_auth_done {
                    return Ok(());
                }
            }
        }
    })();

    if let Ok(mut core) = shared.lock()
        && let Err(error) = core.disconnect_connection(&connection)
    {
        eprintln!("connection cleanup failed: {error}");
    }
    outbox.close();
    let written = writer.join().map_err(|_| {
        context(
            None,
            RuntimeError::Io(std::io::Error::other("connection writer failed")),
        )
    })?;
    result?;
    written.map_err(|error| context(None, error))
}

fn trace_game_send(
    connection: u64,
    frame: &crate::wire::ClearFrame,
    emitters: &mut std::collections::BTreeMap<u64, u64>,
    next_emitter: &mut u64,
) {
    let Some((id, offset)) = crate::wire::decode_message_id(&frame.body) else {
        return;
    };
    let emitter = match id {
        45 => {
            emitters.clear();
            0
        }
        111 => {
            trace_client_sync_flag("sent", connection, &frame.body[offset..], 4);
            0
        }
        103 => {
            trace_physics_counter(connection, 103, &frame.body[offset..]);
            0
        }
        104 => {
            trace_physics_counter(connection, 104, &frame.body[offset..]);
            0
        }
        365 | 368 | 371 | 379 | 1044 => {
            let body = &frame.body[offset..];
            if let Some(sample) = sampled_skill_state(id, body) {
                println!("skill state sent: messageId={id} traceConnection={connection} {sample}");
            }
            0
        }
        1042 | 108 | 110 | 510 => {
            let Some(guid) = frame.body[offset..].first_chunk::<8>() else {
                return;
            };
            let guid = u64::from_be_bytes(*guid);
            match id {
                1042 => *emitters.entry(guid).or_insert_with(|| {
                    *next_emitter += 1;
                    *next_emitter
                }),
                510 => emitters.remove(&guid).unwrap_or(0),
                _ => match emitters.get(&guid) {
                    Some(alias) => *alias,
                    None => return,
                },
            }
        }
        1038 => {
            let body = &frame.body[offset..];
            let Some((_, action_len)) = crate::fields::read_string(body) else {
                return;
            };
            body.get(action_len + 16..)
                .and_then(|rest| rest.first_chunk::<8>())
                .and_then(|guid| emitters.get(&u64::from_be_bytes(*guid)))
                .copied()
                .unwrap_or(0)
        }
        21 | 102 | 301 | 302 | 335 | 345 | 352 | 377 | 1020 | 1036 | 1037 | 1039 | 1046 | 1047
        | 1048 | 1220 => 0,
        _ => return,
    };
    trace_game_frame("sent", id, frame.sequence, connection, emitter);
}

// The optional fixture trace keeps skill state and time, never entity IDs.
fn sampled_skill_state(id: u16, body: &[u8]) -> Option<String> {
    match id {
        365 => Some(format!(
            "fuel={:.2} consuming={}",
            crate::fields::read_f32(body.get(8..)?)?.0,
            body.get(12)?
        )),
        368 => Some(format!("energy={}", crate::fields::read_f32(body.get(8..)?)?.0)),
        371 => {
            let (count, offset) = crate::fields::decode_uleb32(body.get(8..)?)?;
            let ready = body.get(8 + offset + count as usize * 8)?;
            Some(format!("blockCount={count} ready={ready}"))
        }
        379 => Some(format!("inCooldown={}", body.get(16)?)),
        1044 => Some(format!("seconds={}", crate::fields::read_f32(body.get(8..)?)?.0)),
        _ => None,
    }
}

fn trace_client_sync_flag(direction: &str, connection: u64, payload: &[u8], flag_offset: usize) {
    if let Some(frame) = payload.first_chunk::<4>()
        && let Some(flag) = payload.get(flag_offset)
    {
        println!(
            "client pose sync {direction}: traceConnection={connection} sentFrame={} flag={flag}",
            u32::from_be_bytes(*frame)
        );
    }
}

fn trace_physics_counter(connection: u64, id: u16, payload: &[u8]) {
    if let Some(frame) = payload.first_chunk::<4>() {
        println!(
            "scene physics counter: messageId={id} traceConnection={connection} frameCount={}",
            u32::from_be_bytes(*frame)
        );
    }
}

fn trace_client_wheels(connection: u64, payload: &[u8]) {
    let Ok(crate::client_gameplay::Action::ToggleClientSimulate(reply)) =
        crate::client_gameplay::decode(1029, payload)
    else {
        return;
    };
    let wheels = reply.wheel_data.len();
    let driven = reply
        .wheel_data
        .iter()
        .filter(|wheel| wheel.drive_power.abs() > 0.01)
        .count();
    let speed = reply
        .velocity
        .iter()
        .map(|value| value.powi(2))
        .sum::<f32>()
        .sqrt();
    println!(
        "client wheel snapshot: traceConnection={connection} frameCount={} wheels={wheels} drivenWheels={driven} speed={speed:.3}",
        reply.frame_cnt
    );
}

fn trace_client_input_axes(connection: u64, payload: &[u8]) {
    let Some(axes) = payload.get(8..).and_then(|data| data.first_chunk::<12>()) else {
        return;
    };
    let [frame, drive, turn] = axes.as_chunks::<4>().0 else {
        return;
    };
    let frame = u32::from_be_bytes(*frame);
    let drive = f32::from_be_bytes(*drive).abs() > 0.01;
    let turn = f32::from_be_bytes(*turn).abs() > 0.01;
    println!(
        "client control input: traceConnection={connection} frameCount={frame} drive={drive} turn={turn}"
    );
}

fn trace_game_frame(direction: &str, id: u16, sequence: u32, connection: u64, emitter: u64) {
    let epoch_millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    println!(
        "message {direction}: channel=Game messageId={id} frameSequence={sequence} traceConnection={connection} traceEmitter={emitter} epochMillis={epoch_millis}"
    );
}

fn game_message_id_to_log(enabled: bool, channel: Channel, message_id: Option<u16>) -> Option<u16> {
    (enabled && channel == Channel::Game && !matches!(message_id, Some(16 | 1020 | 1028)))
        .then_some(message_id)
        .flatten()
}

fn client_ip_frame(ip: IpAddr) -> Result<crate::wire::ClearFrame, crate::fields::FieldError> {
    let mut body = vec![224];
    body.extend(crate::fields::encode_string(ip.to_string().as_bytes())?);
    Ok(crate::wire::ClearFrame { sequence: 0, body })
}


