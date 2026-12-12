//! SQLite access for the embedded administration runtime.
//!
//! Android borrows the game core's already-open player and lobby stores under
//! the same mutex used by gameplay. The separate-handle backend is retained
//! for standalone embedded callers. Never nest one accessor inside another.
//!
//! rusqlite's Connection is Send, not Sync. A mutex supplies synchronized shared
//! access without new dependencies. Upstream reference:
//! <https://github.com/rusqlite/rusqlite/blob/master/src/lib.rs>.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;

use crate::admin_auth::{self, AuthError};
use crate::admin_store::{self, StoreError};
use crate::lobby_rooms::LobbyStore;
use crate::players::{PlayerStore, PlayerStoreError};

/// The stage and typed underlying cause stay available to the caller. Debug
/// and Display intentionally omit SQL, filenames, account data and tokens.
pub(crate) enum EmbeddedStorageOpenError {
    Players(PlayerStoreError),
    AdminOpen(rusqlite::Error),
    AdminTimeout(rusqlite::Error),
    AdminSchema(StoreError),
    AdminBindings(rusqlite::Error),
    AdminOwner(AuthError),
    Lobby(PlayerStoreError),
    GameLock,
    GameLobbyUnavailable,
}

impl EmbeddedStorageOpenError {
    pub(crate) fn stage(&self) -> &'static str {
        match self {
            Self::Players(_) => "players_open",
            Self::AdminOpen(_) => "admin_open",
            Self::AdminTimeout(_) => "admin_busy_timeout",
            Self::AdminSchema(_) => "admin_schema",
            Self::AdminBindings(_) => "admin_bindings",
            Self::AdminOwner(_) => "admin_owner",
            Self::Lobby(_) => "lobby_open",
            Self::GameLock => "game_lock",
            Self::GameLobbyUnavailable => "game_lobby",
        }
    }

    /// SQLite numeric codes are useful for diagnosis without exposing paths.
    pub(crate) fn sqlite_codes(&self) -> Option<(i32, i32)> {
        let error = match self {
            Self::Players(
                PlayerStoreError::Storage(error) | PlayerStoreError::Initialize(_, error),
            )
            | Self::Lobby(
                PlayerStoreError::Storage(error) | PlayerStoreError::Initialize(_, error),
            )
            | Self::AdminOpen(error)
            | Self::AdminTimeout(error)
            | Self::AdminBindings(error)
            | Self::AdminSchema(StoreError::Storage(error))
            | Self::AdminOwner(AuthError::Storage(error)) => error,
            _ => return None,
        };
        match error {
            rusqlite::Error::SqliteFailure(code, _) => {
                Some((code.extended_code & 0xff, code.extended_code))
            }
            _ => None,
        }
    }
}

impl fmt::Display for EmbeddedStorageOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "embedded storage initialization failed at {}",
            self.stage()
        )?;
        if let Some((primary, extended)) = self.sqlite_codes() {
            write!(f, " (sqlite primary={primary} extended={extended})")?;
        }
        Ok(())
    }
}

impl fmt::Debug for EmbeddedStorageOpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddedStorageOpenError")
            .field("stage", &self.stage())
            .field("sqlite_codes", &self.sqlite_codes())
            .finish()
    }
}

impl std::error::Error for EmbeddedStorageOpenError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EmbeddedStorageLockError {
    Poisoned,
    LobbyUnavailable,
}

impl fmt::Display for EmbeddedStorageLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Poisoned => "embedded storage lock is poisoned",
            Self::LobbyUnavailable => "embedded game lobby storage is unavailable",
        })
    }
}

impl std::error::Error for EmbeddedStorageLockError {}

struct Stores {
    admin: Connection,
    players: PlayerStore,
    lobby: LobbyStore,
}

pub(crate) struct EmbeddedAdminStorage {
    backend: EmbeddedStorageBackend,
}

enum EmbeddedStorageBackend {
    Standalone(Mutex<Stores>),
    Game(Arc<Mutex<crate::identity::IdentityCore>>),
}

impl EmbeddedAdminStorage {
    /// Returns the same default-owner insertion/migration flag as the normal
    /// admin startup. Failure drops already opened handles and never deletes
    /// or replaces the database. External server startup remains unchanged.
    pub(crate) fn open(
        path: &Path,
        now: i64,
        server_host: &str,
    ) -> Result<(Self, bool), EmbeddedStorageOpenError> {
        // Admin migrations refer to the existing players table.
        let players = PlayerStore::open(path).map_err(EmbeddedStorageOpenError::Players)?;
        let admin = Connection::open(path).map_err(EmbeddedStorageOpenError::AdminOpen)?;
        admin
            .busy_timeout(Duration::from_secs(5))
            .map_err(EmbeddedStorageOpenError::AdminTimeout)?;
        admin_store::ensure_schema(&admin).map_err(EmbeddedStorageOpenError::AdminSchema)?;
        admin_auth::ensure_binding_schema(&admin)
            .map_err(EmbeddedStorageOpenError::AdminBindings)?;
        let seeded = admin_auth::ensure_default_admin(&admin, now, server_host)
            .map_err(EmbeddedStorageOpenError::AdminOwner)?;
        let lobby = LobbyStore::open(path).map_err(EmbeddedStorageOpenError::Lobby)?;
        Ok((
            Self {
                backend: EmbeddedStorageBackend::Standalone(Mutex::new(Stores {
                    admin,
                    players,
                    lobby,
                })),
            },
            seeded,
        ))
    }

    /// Initialize admin tables on the live game's player connection. Neither
    /// player, admin nor lobby storage is reopened in this path.
    pub(crate) fn from_game(
        core: Arc<Mutex<crate::identity::IdentityCore>>,
        now: i64,
        server_host: &str,
    ) -> Result<(Self, bool), EmbeddedStorageOpenError> {
        let seeded = {
            let mut game = core
                .lock()
                .map_err(|_| EmbeddedStorageOpenError::GameLock)?;
            if game.embedded_admin_lobby().is_none() {
                return Err(EmbeddedStorageOpenError::GameLobbyUnavailable);
            }
            let connection = game.embedded_admin_players().embedded_admin_connection();
            admin_store::ensure_schema(connection)
                .map_err(EmbeddedStorageOpenError::AdminSchema)?;
            admin_auth::ensure_binding_schema(connection)
                .map_err(EmbeddedStorageOpenError::AdminBindings)?;
            admin_auth::ensure_default_admin(connection, now, server_host)
                .map_err(EmbeddedStorageOpenError::AdminOwner)?
        };
        Ok((
            Self {
                backend: EmbeddedStorageBackend::Game(core),
            },
            seeded,
        ))
    }

    pub(crate) fn with_admin<R>(
        &self,
        operation: impl FnOnce(&mut Connection) -> R,
    ) -> Result<R, EmbeddedStorageLockError> {
        match &self.backend {
            EmbeddedStorageBackend::Standalone(stores) => {
                let mut stores = stores
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                Ok(operation(&mut stores.admin))
            }
            EmbeddedStorageBackend::Game(core) => {
                let mut game = core
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                Ok(operation(
                    game.embedded_admin_players().embedded_admin_connection(),
                ))
            }
        }
    }

    pub(crate) fn with_players<R>(
        &self,
        operation: impl FnOnce(&mut PlayerStore) -> R,
    ) -> Result<R, EmbeddedStorageLockError> {
        match &self.backend {
            EmbeddedStorageBackend::Standalone(stores) => {
                let mut stores = stores
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                Ok(operation(&mut stores.players))
            }
            EmbeddedStorageBackend::Game(core) => {
                let mut game = core
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                Ok(operation(game.embedded_admin_players()))
            }
        }
    }

    pub(crate) fn with_lobby<R>(
        &self,
        operation: impl FnOnce(&mut LobbyStore) -> R,
    ) -> Result<R, EmbeddedStorageLockError> {
        match &self.backend {
            EmbeddedStorageBackend::Standalone(stores) => {
                let mut stores = stores
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                Ok(operation(&mut stores.lobby))
            }
            EmbeddedStorageBackend::Game(core) => {
                let mut game = core
                    .lock()
                    .map_err(|_| EmbeddedStorageLockError::Poisoned)?;
                let lobby = game
                    .embedded_admin_lobby()
                    .ok_or(EmbeddedStorageLockError::LobbyUnavailable)?;
                Ok(operation(lobby))
            }
        }
    }
}


