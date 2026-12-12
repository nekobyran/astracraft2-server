//! Local player persistence backed by SQLite.
//!
                                                                             //! local identity base only. It must not accept official SDK credentials and
//! must never authenticate unconditionally. Session tickets live in a separate
//! follow-up (`SessionStore`), not here.
//!
//! Deliberate omissions: no hashing/checksums, no aliases or compatibility
//! shims, no rate limiting. A credential is exactly the 32 OS-random bytes
//! stored locally and compared as raw bytes.

use std::fmt;
use std::path::Path;

use crate::catalog::{Catalog, CatalogItem, ItemKind};
use crate::economy::{Currency, CurrencyAccount};
use crate::entitlements::AccountInventory;
use argon2::password_hash::{PasswordHash, PasswordHasher, SaltString};
use argon2::{Argon2, PasswordVerifier};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Type ids the garage editor palette accepts: vehicle modules plus the
/// contract's placeable block set, de-duplicated because a few ids appear in
/// both lists.
pub fn module_catalog_ids(inventory: &AccountInventory, catalog: &Catalog) -> Vec<u32> {
    let mut ids = std::collections::BTreeSet::new();
    for item in inventory.items(catalog) {
        // Game423 is decoded by the client's own `xgame.basis.item` template
        // table, and one unknown type id raises `KeyError` there, which aborts
        // the whole bag sync and leaves the garage editor with no modules at
        // all. Contract `BlockItem` ids (for example 3000) are placeable map
        // blocks the vehicle editor table does not contain, so only real
        // module rows may enter this message.
        if matches!(item.kind, ItemKind::Module) {
            ids.insert(item.type_id);
        }
    }
    ids.into_iter().collect()
}

/// `info_block.is_visible_by_gametype` exclusions for the two creative
/// game types. These are the alternative/stage-only block variants that the
/// native Wonder editor must not offer as garage modules.
const CREATIVE_HIDDEN_MODULES: &[u32] = &[
    1041, 1042, 1043, 1044, 1045, 1061, 1062, 1063, 1064, 1065, 1066, 1067, 1068, 1069, 1070, 1072,
    1073, 1081, 1082, 2011, 2012, 2021, 2031, 2041, 4021, 4022, 4041, 4042, 4051, 4052, 4061, 4062,
    4071, 4072, 4091, 4092, 4101, 4102, 4111, 4112, 4121, 4122, 4141, 4142, 5011, 5012, 5021, 5022,
    6011, 6012, 7021, 7022, 9011, 9012, 11011, 11012, 11021, 11022, 11031, 11032, 11041, 11042,
    12090, 1000001, 1002010, 1002011, 1002020, 1002021, 1002030, 1002031, 1002040, 1002041,
    1003020, 1003021, 1003030, 1003031, 1003080, 1003081, 1003090, 1003091, 1003100, 1003101,
    1003102, 1004020, 1004021, 1004022, 1004040, 1004041, 1004042, 1004043, 1004050, 1004051,
    1004052, 1004060, 1004061, 1004070, 1004071, 1004090, 1004091, 1004100, 1004101, 1004110,
    1004111, 1004120, 1004121, 1004140, 1004141, 1004142, 1005010, 1005011, 1005020, 1005021,
    1006010, 1006011, 1007020, 1007021, 1009010, 1009011, 1010010, 1010011, 1011010, 1011011,
    1011020, 1011021, 1011040, 1102010, 1202011, 1203081, 1204021, 1204041, 1204050, 1204060,
    1204070, 3104021, 3111012, 3111041, 3111061, 3211030, 3403070, 3404142, 3411030, 3612041,
    120201111, 40901111, 5004040, 5104010, 5104011, 5004070, 5004071, 5001001, 5005020, 5005021,
    5003010, 5003011, 5004100, 5002010, 5002011, 5002012, 5002013, 5002014, 5004041, 5004101,
    5003101, 5003102, 5003100, 5003201, 5005010, 5004141, 5003020, 5014010, 5014141, 5014071,
    5015010, 5013010, 5015011, 5001101, 5001102, 5001103, 6001001, 6001002, 6001003, 6002001,
    6002002, 6002101, 5202010, 5202020, 5205020, 5205010, 5204010, 5204070, 5204100, 5204090,
    5203010, 5203090, 52010010, 5302010, 5302020, 5303010, 5303080, 5303090, 5304010, 5304100,
    5304050, 5304060, 53010010, 5304110, 5304040, 5309010, 5301030, 5304020, 5304120, 5303030,
    1000102, 1000103, 1000104, 1000105, 1000204, 1000205, 1000206, 1000207, 1000208,
];

/// `info_daily_shop_loop.DAILY_LOOP`: four daily slots, each rotating through
/// the recovered product sequence.
const DAILY_SHOP_LOOP: &[&[&[u32]]] = &[
    &[
        &[100303004],
        &[101101001],
        &[100407001],
        &[100414002],
        &[100409001],
        &[100404005],
        &[100308002],
        &[100501005],
        &[100309005],
        &[100901001],
        &[100402003],
        &[100400302],
        &[100400201],
        &[100402002],
        &[103010101],
        &[100303001],
        &[100309006],
        &[100702001],
        &[100404001],
        &[100502004],
        &[100309002],
        &[100502001],
        &[100411002],
        &[100412001],
        &[100405004],
        &[101001010],
        &[100901004],
        &[101071001],
        &[100400204],
        &[100501003],
        &[100302003],
        &[100404009],
        &[101001005],
        &[101203002],
    ],
    &[
        &[9302],
        &[9205],
        &[9136],
        &[9206],
        &[9107],
        &[9207],
        &[9135],
        &[9303],
        &[9208],
        &[9106],
        &[9102],
        &[9203],
        &[9131],
        &[9201],
        &[9103],
        &[9101],
        &[9202],
        &[9104],
        &[9204],
        &[9105],
    ],
    &[
        &[110015],
        &[140065],
        &[110010],
        &[120001],
        &[120002],
        &[120003],
        &[140064],
        &[120006],
        &[130001],
        &[100010],
        &[110008],
        &[100006],
        &[110004],
        &[110005],
        &[100008],
        &[130002],
        &[100001],
        &[140062],
        &[110012],
        &[100004],
        &[120004],
        &[100005],
        &[140067],
        &[100013],
        &[100007],
        &[110009],
        &[100018],
        &[140063],
        &[100015],
        &[110002],
        &[100009],
        &[100022],
        &[140066],
        &[100024],
        &[110003],
        &[110011],
    ],
    &[
        &[302042],
        &[
            302031, 302032, 302033, 302034, 302035, 302036, 302037, 302038, 302039, 302040,
        ],
        &[
            300031, 300032, 300033, 300034, 300035, 300036, 300037, 300038, 300039, 300040, 300041,
            300042, 300043, 300044, 300045,
        ],
        &[302043],
        &[310006, 320005, 330005, 340005, 350002, 360002, 370003],
        &[
            300054, 300055, 300056, 300057, 300058, 300059, 300060, 300061, 300062, 300063, 300064,
            300065, 300066, 300067, 300068,
        ],
        &[
            300001, 300002, 300003, 300004, 300005, 300006, 300007, 300008, 300009, 300010, 300011,
            300012, 300013, 300014, 300015,
        ],
        &[
            302001, 302002, 302003, 302004, 302005, 302006, 302007, 302008, 302009, 302010,
        ],
        &[
            300046, 300047, 300048, 300049, 300050, 300051, 300052, 300053,
        ],
        &[
            302011, 302012, 302013, 302014, 302015, 302016, 302017, 302018, 302019, 302020,
        ],
        &[
            300069, 300070, 300071, 300072, 300073, 300074, 300075, 300076, 300077, 300078, 300079,
            300080, 300081, 300082, 300083,
        ],
        &[302041],
        &[
            302021, 302022, 302023, 302024, 302025, 302026, 302027, 302028, 302029, 302030,
        ],
    ],
];

/// `info_daily_shop_loop.WEEKLY_LOOP`: two alternating weekly rotations.
const WEEKLY_SHOP_LOOP: &[&[&[u32]]] = &[
    &[&[100308004], &[101001003], &[100702019]],
    &[&[11103], &[11102], &[11201]],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginalShopPrice {
    pub price: u64,
    pub currency: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginalShopSelection {
    pub daily_index: usize,
    pub weekly_index: usize,
}

/// Recovered `info_lobby_items.DATA[*].daily_shop_currency/price` values for
/// every first product in the two original loops. The client prices a shop
/// row from its first type id; the multiplier is 1.0 in `xgame.module.daily_shop`.
pub fn original_shop_price(type_ids: &[u32]) -> Option<OriginalShopPrice> {
    static PRICES: &[(u32, u64, &str)] = &[
        (9101, 20_000, "star_coins"),
        (9102, 20_000, "star_coins"),
        (9103, 20_000, "star_coins"),
        (9104, 20_000, "star_coins"),
        (9105, 20_000, "star_coins"),
        (9106, 20_000, "star_coins"),
        (9107, 20_000, "star_coins"),
        (9131, 20_000, "star_coins"),
        (9135, 20_000, "star_coins"),
        (9136, 20_000, "star_coins"),
        (9201, 20_000, "star_coins"),
        (9202, 20_000, "star_coins"),
        (9203, 20_000, "star_coins"),
        (9204, 20_000, "star_coins"),
        (9205, 20_000, "star_coins"),
        (9206, 20_000, "star_coins"),
        (9207, 20_000, "star_coins"),
        (9208, 20_000, "star_coins"),
        (9302, 20_000, "star_coins"),
        (9303, 20_000, "star_coins"),
        (11102, 16_000, "star_coins"),
        (11103, 36_000, "star_coins"),
        (11201, 16_000, "star_coins"),
        (100001, 10_000, "star_coins"),
        (100004, 10_000, "star_coins"),
        (100005, 10_000, "star_coins"),
        (100006, 10_000, "star_coins"),
        (100007, 10_000, "star_coins"),
        (100008, 10_000, "star_coins"),
        (100009, 10_000, "star_coins"),
        (100010, 10_000, "star_coins"),
        (100013, 10_000, "star_coins"),
        (100015, 10_000, "star_coins"),
        (100018, 10_000, "star_coins"),
        (100022, 13_000, "star_coins"),
        (100024, 13_000, "star_coins"),
        (110002, 10_000, "star_coins"),
        (110003, 12_000, "star_coins"),
        (110004, 12_000, "star_coins"),
        (110005, 10_000, "star_coins"),
        (110008, 12_000, "star_coins"),
        (110009, 10_000, "star_coins"),
        (110010, 10_000, "star_coins"),
        (110011, 10_000, "star_coins"),
        (110012, 10_000, "star_coins"),
        (110015, 13_000, "star_coins"),
        (120001, 10_000, "star_coins"),
        (120002, 10_000, "star_coins"),
        (120003, 12_000, "star_coins"),
        (120004, 12_000, "star_coins"),
        (120006, 12_000, "star_coins"),
        (130001, 12_000, "star_coins"),
        (130002, 12_000, "star_coins"),
        (140062, 10_000, "star_coins"),
        (140063, 10_000, "star_coins"),
        (140064, 10_000, "star_coins"),
        (140065, 10_000, "star_coins"),
        (140066, 12_000, "star_coins"),
        (140067, 12_000, "star_coins"),
        (300001, 25_000, "star_coins"),
        (300031, 30_000, "star_coins"),
        (300046, 18_000, "star_coins"),
        (300054, 32_000, "star_coins"),
        (300069, 35_000, "star_coins"),
        (302001, 45_000, "star_coins"),
        (302011, 43_000, "star_coins"),
        (302021, 42_000, "star_coins"),
        (302031, 52_000, "star_coins"),
        (302041, 18_000, "star_coins"),
        (302042, 18_000, "star_coins"),
        (302043, 18_000, "star_coins"),
        (310006, 49_000, "star_coins"),
        (100302003, 280, "raw_stones"),
        (100303001, 360, "raw_stones"),
        (100303004, 380, "raw_stones"),
        (100308002, 450, "raw_stones"),
        (100308004, 480, "raw_stones"),
        (100309002, 360, "raw_stones"),
        (100309005, 420, "raw_stones"),
        (100309006, 420, "raw_stones"),
        (100400201, 580, "raw_stones"),
        (100400204, 580, "raw_stones"),
        (100400302, 600, "raw_stones"),
        (100402002, 320, "raw_stones"),
        (100402003, 350, "raw_stones"),
        (100404001, 960, "raw_stones"),
        (100404005, 580, "raw_stones"),
        (100404009, 880, "raw_stones"),
        (100405004, 480, "raw_stones"),
        (100407001, 920, "raw_stones"),
        (100409001, 600, "raw_stones"),
        (100411002, 780, "raw_stones"),
        (100412001, 600, "raw_stones"),
        (100414002, 800, "raw_stones"),
        (100501003, 180, "raw_stones"),
        (100501005, 480, "raw_stones"),
        (100502001, 480, "raw_stones"),
        (100502004, 580, "raw_stones"),
        (100702001, 450, "raw_stones"),
        (100702019, 780, "raw_stones"),
        (100901001, 420, "raw_stones"),
        (100901004, 480, "raw_stones"),
        (101001003, 780, "raw_stones"),
        (101001005, 780, "raw_stones"),
        (101001010, 680, "raw_stones"),
        (101071001, 680, "raw_stones"),
        (101101001, 560, "raw_stones"),
        (101203002, 380, "raw_stones"),
        (103010101, 680, "raw_stones"),
    ];
    let first_type_id = *type_ids.first()?;
    PRICES
        .iter()
        .find(|row| row.0 == first_type_id)
        .map(|row| OriginalShopPrice {
            price: row.1,
            currency: row.2,
        })
}

pub fn module_visible_in_game_type(type_id: u32, game_type: Option<&str>) -> bool {
    let Some(game_type) = game_type else {
        return true;
    };
    if !matches!(game_type, "single_train" | "train") {
        return true;
    }
    let self_hidden = matches!(
        type_id,
        3021 | 3022 | 3031 | 3032 | 3081 | 3082 | 3101 | 3102
    ) && game_type == "train";
    !CREATIVE_HIDDEN_MODULES.contains(&type_id) && !self_hidden
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShopCalendar {
    date: String,
    week: String,
    daily_index: usize,
    weekly_index: usize,
}

fn civil_date(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe + era * 400) as i32;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

fn shop_calendar(unix_seconds: u64) -> ShopCalendar {
    // The private server runs in Asia/Singapore, which has no daylight-saving
    // transition. Keep the reset boundary deterministic without a timezone
    // dependency.
    let local_seconds = (unix_seconds as i64).saturating_add(8 * 60 * 60);
    let days = local_seconds.div_euclid(24 * 60 * 60);
    let monday = days - (days + 3).rem_euclid(7);
    let (year, month, day) = civil_date(days);
    let (week_year, week_month, week_day) = civil_date(monday);
    ShopCalendar {
        date: format!("{year:04}{month:02}{day:02}"),
        week: format!("{week_year:04}{week_month:02}{week_day:02}"),
        daily_index: days.rem_euclid(35) as usize,
        weekly_index: (days + 3).div_euclid(7).rem_euclid(2) as usize,
    }
}

fn shop_goods_for_calendar(
    calendar: &ShopCalendar,
) -> (
    Vec<crate::economy_messages::ShopGoods>,
    Vec<crate::economy_messages::ShopGoods>,
) {
    let daily = DAILY_SHOP_LOOP
        .iter()
        .enumerate()
        .map(|(index, rotation)| crate::economy_messages::ShopGoods {
            index: index as u32,
            type_ids: rotation[calendar.daily_index % rotation.len()].to_vec(),
        })
        .collect();
    let featured = WEEKLY_SHOP_LOOP[calendar.weekly_index]
        .iter()
        .enumerate()
        .map(|(index, type_ids)| crate::economy_messages::ShopGoods {
            index: index as u32,
            type_ids: type_ids.to_vec(),
        })
        .collect();
    (daily, featured)
}

/// The server-selected original shop rows for a timestamp. `now` is Unix
/// seconds, matching the native calendar fields sent in 1631.
pub fn original_shop_for_time(
    now: i64,
) -> (
    OriginalShopSelection,
    Vec<crate::economy_messages::ShopGoods>,
    Vec<crate::economy_messages::ShopGoods>,
) {
    let calendar = shop_calendar(now.max(0) as u64);
    let (daily, featured) = shop_goods_for_calendar(&calendar);
    (
        OriginalShopSelection {
            daily_index: calendar.daily_index,
            weekly_index: calendar.weekly_index,
        },
        daily,
        featured,
    )
}

/// Local player identifier: the SQLite INTEGER primary key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PlayerId(i64);

impl PlayerId {
    pub fn get(self) -> i64 {
        self.0
    }

    /// Wrap a raw id received from wire/JSON token parsing. Unknown ids are
    /// rejected later by `authenticate`; this only carries the number through.
    pub fn from_i64(value: i64) -> Self {
        Self(value)
    }
}

impl fmt::Debug for PlayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PlayerId").field(&self.0).finish()
    }
}

/// A 32-byte local credential. Never printed; `Debug` hides the bytes.
pub struct PlayerCredential([u8; 32]);

impl PlayerCredential {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn generate() -> Result<Self, PlayerStoreError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|_| PlayerStoreError::Random)?;
        Ok(Self(bytes))
    }
}

impl fmt::Debug for PlayerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PlayerCredential(<redacted>)")
    }
}

/// A persisted player record.
#[derive(Clone, PartialEq, Eq)]
pub struct Player {
    pub id: PlayerId,
    pub name: String,
    pub enabled: bool,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Admin-facing session statistics. Values are `None` while the underlying
/// event has never been observed for this account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerSessionStats {
    pub last_login_at: Option<i64>,
    pub play_seconds: Option<i64>,
    pub device_count: Option<u32>,
}

/// Raw row used by `authenticate` so credential, flag and record come from a
/// single read.
struct PlayerRow {
    id: PlayerId,
    name: String,
    enabled: bool,
    credential: Vec<u8>,
}

/// Errors carry no player name or credential bytes.
#[derive(Debug)]
pub enum PlayerStoreError {
    InvalidAccountRequest,
    InvalidAccount,
    AccountExists,
    RegistrationInviteRequired,
    InvalidRegistrationInvite,
    InvalidCredentials,
    PasswordHash,
    Field(crate::fields::FieldError),
    UnknownItem,
    ItemNotOwned,
    InsufficientFunds,
    InvalidBalance,
    InvalidGuide,
    InvalidStage,
    InvalidBlueprint,
    InvalidPartyMap,
    InvalidPartyEditor,
    InvalidCredential,
    PlayerDisabled,
    NotFound,
    Storage(rusqlite::Error),
    Initialize(&'static str, rusqlite::Error),
    Random,
}

impl fmt::Display for PlayerStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAccountRequest => f.write_str("malformed account request"),
            Self::InvalidAccount => f.write_str("account email or password is not acceptable"),
            Self::AccountExists => f.write_str("account already registered"),
            Self::RegistrationInviteRequired => f.write_str("registration invitation required"),
            Self::InvalidRegistrationInvite => f.write_str("invalid registration invitation"),
            Self::InvalidCredentials => f.write_str("wrong account email or password"),
            Self::PasswordHash => f.write_str("password hash operation failed"),
            Self::Field(_) => f.write_str("account field encoding failed"),
            Self::UnknownItem => f.write_str("item is not in the original catalog"),
            Self::ItemNotOwned => f.write_str("item is not owned by this player"),
            Self::InsufficientFunds => f.write_str("insufficient virtual currency"),
            Self::InvalidBalance => f.write_str("balance is outside the supported currency range"),
            Self::InvalidGuide => f.write_str("guide flags exceed the original frame capacity"),
            Self::InvalidStage => f.write_str("invalid stage completion record"),
            Self::InvalidBlueprint => f.write_str("invalid blueprint record"),
            Self::InvalidPartyMap => f.write_str("invalid party map record"),
            Self::InvalidPartyEditor => f.write_str("invalid party editor record"),
            Self::InvalidCredential => f.write_str("invalid credential"),
            Self::PlayerDisabled => f.write_str("player is disabled"),
            Self::NotFound => f.write_str("player not found"),
            Self::Storage(error) => format_storage_error(f, error),
            Self::Initialize(stage, error) => {
                write!(f, "{stage}: ")?;
                format_storage_error(f, error)?;
                #[cfg(target_os = "android")]
                if *stage == "store_connection_open" {
                    crate::sqlite_diagnostics::append(f)?;
                }
                Ok(())
            }
            Self::Random => f.write_str("random source unavailable"),
        }
    }
}

fn format_storage_error(f: &mut fmt::Formatter<'_>, error: &rusqlite::Error) -> fmt::Result {
    match error {
        rusqlite::Error::SqliteFailure(error, _) => write!(
            f,
            "player storage error: sqlite primary={} extended={}",
            error.extended_code & 0xff,
            error.extended_code
        ),
        _ => f.write_str("player storage error: non-sqlite"),
    }
}

impl std::error::Error for PlayerStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) | Self::Initialize(_, error) => Some(error),
            Self::Field(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for PlayerStoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<crate::fields::FieldError> for PlayerStoreError {
    fn from(error: crate::fields::FieldError) -> Self {
        Self::Field(error)
    }
}

/// SQLite-backed local player store.
pub struct PlayerStore {
    connection: Connection,
    path: std::path::PathBuf,
    clan_schema_ready: bool,
}

                                                              fn qq_number(email: &str) -> Option<&str> {
    let (number, domain) = email.split_once('@')?;
    let valid = domain == "qq.com"
        && (5..=11).contains(&number.len())
        && number.bytes().all(|byte| byte.is_ascii_digit());
    valid.then_some(number)
}

fn check_login_password(password: &str) -> Result<(), PlayerStoreError> {
    let length = password.chars().count();
    if !(1..=64).contains(&length) || password.chars().any(char::is_control) {
        return Err(PlayerStoreError::InvalidAccount);
    }
    Ok(())
}

fn check_general_email(email: &str) -> Result<(), PlayerStoreError> {
    if email.is_empty()
        || email.len() > 254
        || !email.is_ascii()
        || email
            .chars()
            .any(|c| c.is_ascii_whitespace() || c.is_ascii_control())
    {
        return Err(PlayerStoreError::InvalidAccount);
    }
    let (local, domain) = email
        .split_once('@')
        .ok_or(PlayerStoreError::InvalidAccount)?;
    if local.is_empty() || domain.is_empty() || domain.contains('@') || !domain.contains('.') {
        return Err(PlayerStoreError::InvalidAccount);
    }
    for part in domain.split('.') {
        if part.is_empty() {
            return Err(PlayerStoreError::InvalidAccount);
        }
    }
    Ok(())
}

fn check_password(password: &str) -> Result<(), PlayerStoreError> {
    let length = password.chars().count();
    if !(6..=64).contains(&length) || password.chars().any(char::is_control) {
        return Err(PlayerStoreError::InvalidAccount);
    }
    Ok(())
}

/// Argon2id over a fresh 16-byte OS salt. The PHC string keeps salt and cost
/// parameters beside the digest, so the account table needs no extra columns.
fn hash_password(password: &str) -> Result<String, PlayerStoreError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| PlayerStoreError::Random)?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| PlayerStoreError::PasswordHash)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| PlayerStoreError::PasswordHash)
}

fn verify_password(stored: &str, password: &str) -> Result<bool, PlayerStoreError> {
    let parsed = PasswordHash::new(stored).map_err(|_| PlayerStoreError::PasswordHash)?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

fn insert_account(
    transaction: &rusqlite::Transaction<'_>,
    email: &str,
    name: &str,
    password_hash: &str,
    created_at: i64,
) -> Result<Player, PlayerStoreError> {
    let credential = PlayerCredential::generate()?;
    transaction.execute(
        // `created_at` is read by the administration panel; older stores gain
        // the column through `admin_store::ensure_schema`.
        "INSERT INTO players (name, credential, enabled, created_at) VALUES (?1, ?2, 1, ?3)",
        params![name, credential.as_bytes().as_slice(), created_at],
    )?;
    let id = PlayerId(transaction.last_insert_rowid());
    transaction.execute(
        "INSERT INTO player_accounts (email, player_id, password_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![email, id.get(), password_hash, created_at],
    )?;
    Ok(Player {
        id,
        name: name.to_owned(),
        enabled: true,
    })
}

fn party_map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PartyMapRecord> {
    Ok(PartyMapRecord {
        name: row.get(0)?,
        scene_id: row.get(1)?,
        blocks: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}
fn item_kind_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<ItemKind> {
    let value: String = row.get(index)?;
    ItemKind::parse(&value).ok_or(rusqlite::Error::InvalidColumnType(
        index,
        "kind".into(),
        rusqlite::types::Type::Text,
    ))
}

/// One owner-scoped party/creative map row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartyMapRecord {
    pub name: String,
    pub scene_id: u32,
    pub blocks: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn party_editor_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PartyEditorRecord> {
    Ok(PartyEditorRecord {
        party_id: row.get::<_, i64>(0)? as u64,
        owner: row.get::<_, i64>(1)? as u64,
        name: row.get(2)?,
        introduction: row.get(3)?,
        common_config: row.get(4)?,
        game_type_config: row.get(5)?,
        editor_match_type: row.get(6)?,
        scene_type: row.get(7)?,
        blocks: row.get(8)?,
        items: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

/// One persisted party-editor record. `blocks` and `items` are the native
/// editor payloads encoded by `party::PartyCircuit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartyEditorRecord {
    pub party_id: u64,
    pub owner: u64,
    pub name: String,
    pub introduction: String,
    pub common_config: String,
    pub game_type_config: String,
    pub editor_match_type: u32,
    pub scene_type: u32,
    pub blocks: Vec<u8>,
    pub items: Vec<u8>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl PlayerStore {
    pub(crate) fn embedded_admin_connection(&mut self) -> &mut Connection {
        &mut self.connection
    }

    pub(crate) fn community_unread_counts(
        &self,
        player: PlayerId,
    ) -> Result<Vec<(u8, u32)>, rusqlite::Error> {
        crate::identity::identity_moments_social::unread_counts_if_initialized(
            &self.connection,
            player.get(),
        )
    }

    pub(crate) fn arena_capacity(
        &self,
        match_type: u16,
        default: usize,
    ) -> Result<usize, PlayerStoreError> {
        crate::room_capacity::effective_capacity(&self.connection, match_type, default)
            .map_err(PlayerStoreError::Storage)
    }

    pub(crate) fn player_clan_snapshot(
        &self,
        player: PlayerId,
    ) -> Result<Option<serde_json::Value>, PlayerStoreError> {
        crate::clans::player_snapshot(&self.connection, player.get())
            .map_err(PlayerStoreError::Storage)
    }

    pub(crate) fn execute_clan_action(
        &mut self,
        player: PlayerId,
        request: crate::clans::GameClanRequest,
    ) -> Result<crate::clans::GameClanOutcome, crate::clans::ClanError> {
        if !self.clan_schema_ready {
            crate::admin_store::ensure_schema(&self.connection)?;
            crate::clans::ensure_schema(&self.connection)?;
            self.clan_schema_ready = true;
        }
        crate::clans::game_action(&mut self.connection, player.get(), request)
    }

    /// Wall-clock milliseconds used to order blueprint saves.
    fn now_millis() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
    }

    /// Open (creating if absent) the store at `path` and ensure the schema.
    pub fn open(path: &Path) -> Result<Self, PlayerStoreError> {
        #[cfg(target_os = "android")]
        crate::sqlite_diagnostics::clear_for_database(path);
        let path_buf = path.to_path_buf();
        let connection = Connection::open(path)
            .map_err(|error| PlayerStoreError::Initialize("store_connection_open", error))?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|error| PlayerStoreError::Initialize("store_busy_timeout", error))?;
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS players (
                 id         INTEGER PRIMARY KEY AUTOINCREMENT,
                 name       TEXT NOT NULL,
                 credential BLOB NOT NULL CHECK (length(credential) = 32),
                 enabled    INTEGER NOT NULL DEFAULT 1,
                 created_at INTEGER NOT NULL DEFAULT 0,
                 last_login_at INTEGER,
                 play_seconds INTEGER
             );
             CREATE TABLE IF NOT EXISTS player_devices (
                 player_id  INTEGER NOT NULL,
                 device_id  TEXT NOT NULL,
                 first_seen INTEGER NOT NULL,
                 last_seen  INTEGER NOT NULL,
                 PRIMARY KEY (player_id, device_id)
             );
             CREATE TABLE IF NOT EXISTS player_game_settings (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 name TEXT NOT NULL,
                 value INTEGER NOT NULL,
                 PRIMARY KEY (player_id, name)
             );
             CREATE TABLE IF NOT EXISTS player_game_init_cores (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 game_type TEXT NOT NULL,
                 block_type INTEGER NOT NULL,
                 PRIMARY KEY (player_id, game_type)
             );
             CREATE TABLE IF NOT EXISTS player_garage_cores (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 garage_type INTEGER NOT NULL,
                 block_type INTEGER NOT NULL,
                 PRIMARY KEY (player_id, garage_type)
             );
             CREATE TABLE IF NOT EXISTS player_blueprints (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 blueprint_id INTEGER NOT NULL,
                 garage_mode INTEGER NOT NULL,
                 native_data BLOB NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (player_id, blueprint_id)
             );
             CREATE INDEX IF NOT EXISTS player_blueprints_by_mode
                 ON player_blueprints (player_id, garage_mode, blueprint_id);
             CREATE TABLE IF NOT EXISTS player_selected_blueprints (
                 player_id INTEGER NOT NULL,
                 garage_mode INTEGER NOT NULL,
                 blueprint_id INTEGER NOT NULL,
                 PRIMARY KEY (player_id, garage_mode),
                 FOREIGN KEY (player_id, blueprint_id)
                     REFERENCES player_blueprints (player_id, blueprint_id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS player_active_combat_blueprints (
                 player_id INTEGER PRIMARY KEY,
                 blueprint_id INTEGER NOT NULL,
                 FOREIGN KEY (player_id, blueprint_id)
                     REFERENCES player_blueprints (player_id, blueprint_id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS player_starter_blueprints (
                 player_id INTEGER NOT NULL,
                 blueprint_id INTEGER NOT NULL,
                 PRIMARY KEY (player_id, blueprint_id),
                 FOREIGN KEY (player_id, blueprint_id)
                     REFERENCES player_blueprints (player_id, blueprint_id) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS player_guides (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 guide_id INTEGER NOT NULL,
                 started INTEGER NOT NULL DEFAULT 0,
                 activated INTEGER NOT NULL DEFAULT 0,
                 completed INTEGER NOT NULL DEFAULT 0,
                 start_text TEXT,
                 completion_text TEXT,
                 PRIMARY KEY (player_id, guide_id)
             );
             CREATE TABLE IF NOT EXISTS player_stage_completions (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 stage_id INTEGER NOT NULL,
                 category INTEGER NOT NULL,
                 stars INTEGER NOT NULL,
                 PRIMARY KEY (player_id, stage_id)
             );
             CREATE TABLE IF NOT EXISTS player_entitlements (
                 player_id INTEGER PRIMARY KEY REFERENCES players(id),
                 all_catalog INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS player_owned_items (
                 guid INTEGER PRIMARY KEY AUTOINCREMENT,
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 kind TEXT NOT NULL,
                 type_id INTEGER NOT NULL,
                 amount INTEGER NOT NULL DEFAULT 1 CHECK (amount > 0),
                 UNIQUE (player_id, kind, type_id)
             );
             CREATE TABLE IF NOT EXISTS player_equipped_items (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 slot INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 type_id INTEGER NOT NULL,
                 PRIMARY KEY (player_id, slot, kind)
             );
             CREATE TABLE IF NOT EXISTS player_currency_accounts (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 currency TEXT NOT NULL,
                 balance INTEGER NOT NULL CHECK (balance >= 0),
                 unlimited INTEGER NOT NULL,
                 PRIMARY KEY (player_id, currency)
             );
             CREATE TABLE IF NOT EXISTS player_gift_purchases (
                 player_id INTEGER NOT NULL REFERENCES players(id),
                 gift_id INTEGER NOT NULL,
                 period_key TEXT NOT NULL,
                 purchased INTEGER NOT NULL CHECK (purchased >= 0),
                 PRIMARY KEY (player_id, gift_id, period_key)
             );
             CREATE TABLE IF NOT EXISTS player_combat_emoji (
                 player_id INTEGER PRIMARY KEY REFERENCES players(id),
                 native_literal TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS player_accounts (
                 email         TEXT PRIMARY KEY,
                 player_id     INTEGER NOT NULL UNIQUE REFERENCES players(id),
                 password_hash TEXT NOT NULL,
                 created_at    INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS party_maps (
                 id              INTEGER PRIMARY KEY AUTOINCREMENT,
                 owner_player_id INTEGER NOT NULL REFERENCES players(id),
                 name            TEXT NOT NULL,
                 scene_id        INTEGER NOT NULL,
                 blocks          BLOB NOT NULL,
                 created_at      INTEGER NOT NULL,
                 updated_at      INTEGER NOT NULL,
                 UNIQUE (owner_player_id, name)
             );
             CREATE INDEX IF NOT EXISTS party_maps_by_owner
                 ON party_maps (owner_player_id, updated_at);
             CREATE TABLE IF NOT EXISTS party_editors (
                 party_id          INTEGER PRIMARY KEY,
                 owner_player_id   INTEGER NOT NULL REFERENCES players(id),
                 name              TEXT NOT NULL,
                 introduction      TEXT NOT NULL,
                 common_config     TEXT NOT NULL,
                 game_type_config  TEXT NOT NULL,
                 editor_match_type INTEGER NOT NULL,
                 scene_type        INTEGER NOT NULL,
                 blocks            BLOB NOT NULL,
                 items             BLOB NOT NULL,
                 created_at        INTEGER NOT NULL,
                 updated_at        INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS party_editors_by_owner
                 ON party_editors (owner_player_id, updated_at);",
            )
            .map_err(|error| PlayerStoreError::Initialize("store_schema_init", error))?;
        crate::registration_invites::ensure_schema(&connection)
            .map_err(|error| PlayerStoreError::Initialize("registration_invites_schema", error))?;
        // Existing stores predate gift stack quantities. Add the column only
        // when absent so opening the same database remains idempotent.
        let has_amount = connection
            .prepare("PRAGMA table_info(player_owned_items)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .any(|column| column == "amount");
        if !has_amount {
            connection
                .execute(
                    "ALTER TABLE player_owned_items
                     ADD COLUMN amount INTEGER NOT NULL DEFAULT 1 CHECK (amount > 0)",
                    [],
                )
                .map_err(|error| {
                    PlayerStoreError::Initialize("store_owned_items_amount", error)
                })?;
        }
        // `garage_mode` is a derived cache column. Repair rows written by the
        // former `id % 100` derivation so an existing store answers the
        // current `get_garage_type` rule without a schema or data rewrite.
        connection
            .execute(
                "UPDATE player_blueprints
                SET garage_mode = CASE WHEN blueprint_id = 0 THEN 3 ELSE blueprint_id / 100 END
              WHERE garage_mode <> CASE WHEN blueprint_id = 0 THEN 3 ELSE blueprint_id / 100 END",
                [],
            )
            .map_err(|error| PlayerStoreError::Initialize("store_blueprint_update", error))?;
        // Stores created before the recency column existed keep their rows;
        // only the robot-template ordering reads it.
        let _ = connection.execute(
            "ALTER TABLE player_blueprints ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0",
            [],
        );
        // Administration columns: registration time for the panel, login
        // recency, playtime and the 30-day soft-delete window.
        let _ = connection.execute(
            "ALTER TABLE players ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0",
            [],
        );
        for column in [
            "last_login_at INTEGER",
            "play_seconds INTEGER",
            "deleted_at INTEGER",
            "purge_after INTEGER",
        ] {
            let _ = connection.execute(&format!("ALTER TABLE players ADD COLUMN {column}"), []);
        }
        Ok(Self {
            connection,
            path: path_buf,
            clan_schema_ready: false,
        })
    }

    /// File behind this store. The penalty gate reads the same database.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Serialize a multi-table purchase before reading limits and balances.
    pub(crate) fn begin_immediate(
        &mut self,
    ) -> Result<rusqlite::Transaction<'_>, PlayerStoreError> {
        self.connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(PlayerStoreError::from)
    }

    /// Administration columns written by real sessions. Every field stays
    /// `None` until a login or a credited play segment supplies it.
    pub fn session_stats(&self, id: PlayerId) -> Result<PlayerSessionStats, PlayerStoreError> {
        let (last_login_at, play_seconds, devices): (Option<i64>, Option<i64>, i64) = self
            .connection
            .query_row(
                "SELECT p.last_login_at, p.play_seconds,
                        (SELECT COUNT(*) FROM player_devices d WHERE d.player_id = p.id)
                   FROM players p WHERE p.id = ?1",
                params![id.get()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(PlayerStoreError::NotFound)?;
        Ok(PlayerSessionStats {
            last_login_at,
            play_seconds,
            device_count: (devices > 0).then_some(devices as u32),
        })
    }

    /// Record one successful login. `device` is written only when the login
    /// request carried a real device identifier; distinct values count as
    /// distinct devices, repeated logins only refresh `last_seen`.
    pub fn record_player_login(
        &self,
        id: PlayerId,
        at: i64,
        device: Option<&str>,
    ) -> Result<(), PlayerStoreError> {
        self.connection.execute(
            "UPDATE players SET last_login_at = ?1 WHERE id = ?2",
            params![at, id.get()],
        )?;
        if let Some(device) = device.map(str::trim).filter(|value| !value.is_empty()) {
            self.connection.execute(
                "INSERT INTO player_devices (player_id, device_id, first_seen, last_seen)
                 VALUES (?1, ?2, ?3, ?3)
                 ON CONFLICT (player_id, device_id)
                 DO UPDATE SET last_seen = excluded.last_seen",
                params![id.get(), device, at],
            )?;
        }
        Ok(())
    }

    /// Add credited whole seconds to the persisted total. The rule runs in
    /// SQL so a reconnect or a second process can never reset the value.
    pub fn add_play_seconds(&self, id: PlayerId, seconds: u64) -> Result<(), PlayerStoreError> {
        if seconds == 0 {
            return Ok(());
        }
        let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
        self.connection.execute(
            "UPDATE players SET play_seconds = COALESCE(play_seconds, 0) + ?1
              WHERE id = ?2",
            params![seconds, id.get()],
        )?;
        Ok(())
    }

    pub fn set_full_catalog_ownership(
        &self,
        player: PlayerId,
        enabled: bool,
    ) -> Result<(), PlayerStoreError> {
        self.connection.execute("INSERT INTO player_entitlements (player_id, all_catalog) VALUES (?1, ?2) ON CONFLICT (player_id) DO UPDATE SET all_catalog = excluded.all_catalog", params![player.get(), enabled])?;
        Ok(())
    }

    /// Private-server policy, applied to both new and returning local accounts.
    /// Existing stored funds are preserved; the authorization is persistent.
    pub fn initialize_private_account(
        &mut self,
        player: PlayerId,
        catalog: &Catalog,
    ) -> Result<(), PlayerStoreError> {
        self.grant_full_catalog(player, catalog)?;
        for currency in [Currency::StarCoins, Currency::RawStones] {
            let mut account = self.currency_account(player, currency)?;
            account.unlimited = true;
            self.set_currency_account(player, currency, account)?;
        }
        Ok(())
    }

    pub fn account_sync_messages(
        &self,
        player: PlayerId,
        catalog: &Catalog,
    ) -> Result<Vec<Vec<u8>>, PlayerStoreError> {
        use crate::economy_messages;
        let inventory = self.account_inventory(player)?;
        // The editor palette is filled by Game423 only. Vehicle modules and the
        // contract's placeable block set both belong there, and the same type id
        // may appear in both lists, so keep one entry per id.
        let blocks = module_catalog_ids(&inventory, catalog);
        let bag: Vec<_> = blocks
            .iter()
            .map(|type_id| crate::trial_messages::ItemAmount {
                type_id: *type_id,
                amount: 999,
            })
            .collect();
        let mut messages = vec![
            economy_messages::encode_theme_sync(catalog.themes())?,
            // The garage editor palette is filled only by Game423
            // `c_item_sync_bag`; inventory pages never carry modules.
            crate::trial_messages::encode_item_sync_bag(&bag),
            economy_messages::encode_block_unlock_sync(&blocks)?,
            // The original c_sync_self_skin handler ignores its skin array.
            // Actual module-skin ownership is inventory page 7; equipment is
            // saved in the existing full blueprint data.
            economy_messages::encode_self_skin(&[], &[])?,
        ];
        let records = self.inventory_records(player, catalog)?;
        // Every page the catalog can fill is synced; the five legacy pages stay
        // present even for an empty catalog so existing clients always receive
        // their baseline panels.
        let mut pages: Vec<u32> = (1..=21)
            .filter(|page| records.iter().any(|(item_page, _)| item_page == page))
            .collect();
        for page in [4, 7, 13, 20, 21] {
            if !pages.contains(&page) {
                pages.push(page);
            }
        }
        pages.sort_unstable();
        for page in pages {
            let items: Vec<_> = records
                .iter()
                .filter(|(item_page, _)| *item_page == page)
                .map(|(_, record)| *record)
                .collect();
            messages.push(economy_messages::encode_inventory_sync(page, &items)?);
        }
        for (_, item) in inventory.equipped {
            if let Some(body) =
                economy_messages::encode_profile_item(player.get() as u64, item.type_id, item.kind)
            {
                messages.push(body);
            }
        }
        messages.push(economy_messages::encode_combat_emoji_set(
            &self.combat_emoji_set(player)?,
        )?);
        // Game1631 opens the native daily shop. These product ids come from
        // info_daily_shop_loop's four daily groups; without this sync the
        // client keeps every daily-shop page empty.
        let calendar = shop_calendar(Self::now_millis().max(0) as u64 / 1_000);
        if !catalog.items().is_empty() {
            let (daily_goods, featured_goods) = shop_goods_for_calendar(&calendar);
            messages.push(economy_messages::encode_shop_sync(
                &calendar.date,
                &calendar.week,
                0,
                &[],
                &daily_goods,
                &featured_goods,
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
            )?);
        }
        // Game1635 initializes gacha_shop.exchange_pool_id and
        // exchange_module_pool_id from the client's bundled turn tables.
        // fragment_shop_panel reads those two pools when it opens.
        messages.push(economy_messages::encode_shop_gacha_sync(
            &calendar.date,
            &[],
            &[],
        )?);
        let cash = self
            .currency_account(player, Currency::StarCoins)?
            .wire_balance()
            .map_err(|_| PlayerStoreError::InvalidBalance)?;
        let gem = self
            .currency_account(player, Currency::RawStones)?
            .wire_balance()
            .map_err(|_| PlayerStoreError::InvalidBalance)?;
        messages.push(economy_messages::encode_cash_sync(cash, gem, 0, 0)?);
        Ok(messages)
    }

    pub fn account_inventory(
        &self,
        player: PlayerId,
    ) -> Result<AccountInventory, PlayerStoreError> {
        self.load(player)?;
        let all_catalog = self
            .connection
            .query_row(
                "SELECT all_catalog FROM player_entitlements WHERE player_id = ?1",
                params![player.get()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        let mut statement = self.connection.prepare("SELECT kind, type_id FROM player_owned_items WHERE player_id = ?1 ORDER BY kind, type_id")?;
        let owned = statement
            .query_map(params![player.get()], |row| {
                Ok(CatalogItem {
                    kind: item_kind_row(row, 0)?,
                    type_id: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut statement = self.connection.prepare("SELECT slot, kind, type_id FROM player_equipped_items WHERE player_id = ?1 ORDER BY slot, kind")?;
        let equipped = statement
            .query_map(params![player.get()], |row| {
                Ok((
                    row.get(0)?,
                    CatalogItem {
                        kind: item_kind_row(row, 1)?,
                        type_id: row.get(2)?,
                    },
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(AccountInventory {
            all_catalog,
            owned,
            equipped,
        })
    }

    pub fn equip_item(
        &self,
        player: PlayerId,
        slot: u32,
        item: CatalogItem,
        catalog: &Catalog,
    ) -> Result<(), PlayerStoreError> {
        if !catalog.contains(item.kind, item.type_id) {
            return Err(PlayerStoreError::UnknownItem);
        }
        if !self.account_inventory(player)?.owns(catalog, item) {
            return Err(PlayerStoreError::ItemNotOwned);
        }
        self.connection.execute("INSERT INTO player_equipped_items (player_id, slot, kind, type_id) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (player_id, slot, kind) DO UPDATE SET type_id = excluded.type_id", params![player.get(), slot, item.kind.as_str(), item.type_id])?;
        Ok(())
    }

    pub fn unequip_item(
        &self,
        player: PlayerId,
        slot: u32,
        kind: ItemKind,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        self.connection.execute(
            "DELETE FROM player_equipped_items WHERE player_id = ?1 AND slot = ?2 AND kind = ?3",
            params![player.get(), slot, kind.as_str()],
        )?;
        Ok(())
    }

    pub fn currency_account(
        &self,
        player: PlayerId,
        currency: Currency,
    ) -> Result<CurrencyAccount, PlayerStoreError> {
        self.load(player)?;
        Ok(self.connection.query_row("SELECT balance, unlimited FROM player_currency_accounts WHERE player_id = ?1 AND currency = ?2", params![player.get(), currency.as_str()], |row| Ok(CurrencyAccount { balance: row.get::<_,i64>(0)? as u64, unlimited: row.get(1)? })).optional()?.unwrap_or_default())
    }

    /// Persist one stable inventory GUID per catalog item for this account.
    pub fn grant_full_catalog(
        &mut self,
        player: PlayerId,
        catalog: &Catalog,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        let transaction = self.connection.transaction()?;
        transaction.execute("INSERT INTO player_entitlements (player_id, all_catalog) VALUES (?1, 1) ON CONFLICT (player_id) DO UPDATE SET all_catalog = 1", params![player.get()])?;
        {
            let mut insert = transaction.prepare("INSERT OR IGNORE INTO player_owned_items (player_id, kind, type_id) VALUES (?1, ?2, ?3)")?;
            for item in catalog.items() {
                insert.execute(params![player.get(), item.kind.as_str(), item.type_id])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn inventory_records(
        &self,
        player: PlayerId,
        catalog: &Catalog,
    ) -> Result<Vec<(u32, crate::economy_messages::InventoryItem)>, PlayerStoreError> {
        self.load(player)?;
        let mut query = self.connection.prepare(
            "SELECT guid, kind, type_id, amount
               FROM player_owned_items
              WHERE player_id = ?1
              ORDER BY kind, type_id",
        )?;
        let rows = query.query_map(params![player.get()], |row| {
            let amount: i64 = row.get(3)?;
            Ok((
                row.get::<_, i64>(0)? as u64,
                CatalogItem {
                    kind: item_kind_row(row, 1)?,
                    type_id: row.get(2)?,
                },
                u32::try_from(amount)
                    .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(3, amount))?,
            ))
        })?;
        let mut records = Vec::new();
        for row in rows {
            let (guid, item, amount) = row?;
            if catalog.contains(item.kind, item.type_id)
                && let Some(page) = item.kind.inventory_page()
            {
                records.push((
                    page,
                    crate::economy_messages::InventoryItem {
                        guid,
                        type_id: item.type_id,
                        amount,
                        init_time: 0,
                        unlocked: 1,
                        expired_time: 0,
                    },
                ));
            }
        }
        Ok(records)
    }

    pub fn set_currency_account(
        &self,
        player: PlayerId,
        currency: Currency,
        account: CurrencyAccount,
    ) -> Result<(), PlayerStoreError> {
        account
            .wire_balance()
            .map_err(|_| PlayerStoreError::InvalidBalance)?;
        let balance =
            i64::try_from(account.balance).map_err(|_| PlayerStoreError::InvalidBalance)?;
        self.connection.execute("INSERT INTO player_currency_accounts (player_id, currency, balance, unlimited) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (player_id, currency) DO UPDATE SET balance = excluded.balance, unlimited = excluded.unlimited", params![player.get(), currency.as_str(), balance, account.unlimited])?;
        Ok(())
    }

    /// The predicate and decrement occur in one SQLite statement.
    pub fn spend_currency(
        &self,
        player: PlayerId,
        currency: Currency,
        amount: u64,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        let amount = i64::try_from(amount).map_err(|_| PlayerStoreError::InvalidBalance)?;
        let changed = self.connection.execute("UPDATE player_currency_accounts SET balance = CASE WHEN unlimited THEN balance ELSE balance - ?3 END WHERE player_id = ?1 AND currency = ?2 AND (unlimited OR balance >= ?3)", params![player.get(), currency.as_str(), amount])?;
        if changed == 0 {
            return Err(PlayerStoreError::InsufficientFunds);
        }
        Ok(())
    }

    /// `price` comes from the server's recovered shop table, never client input.
    pub fn purchase_item(
        &mut self,
        player: PlayerId,
        item: CatalogItem,
        catalog: &Catalog,
        currency: Currency,
        price: u64,
    ) -> Result<(), PlayerStoreError> {
        if !catalog.contains(item.kind, item.type_id) {
            return Err(PlayerStoreError::UnknownItem);
        }
        let price = i64::try_from(price).map_err(|_| PlayerStoreError::InvalidBalance)?;
        let transaction = self.connection.transaction()?;
        let owned: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM player_owned_items WHERE player_id = ?1 AND kind = ?2 AND type_id = ?3) OR EXISTS(SELECT 1 FROM player_entitlements WHERE player_id = ?1 AND all_catalog = 1)", params![player.get(), item.kind.as_str(), item.type_id], |row| row.get(0))?;
        if owned {
            return Ok(());
        }
        transaction.execute("INSERT OR IGNORE INTO player_currency_accounts (player_id, currency, balance, unlimited) VALUES (?1, ?2, 0, 0)", params![player.get(), currency.as_str()])?;
        let changed = transaction.execute("UPDATE player_currency_accounts SET balance = CASE WHEN unlimited THEN balance ELSE balance - ?3 END WHERE player_id = ?1 AND currency = ?2 AND (unlimited OR balance >= ?3)", params![player.get(), currency.as_str(), price])?;
        if changed == 0 {
            return Err(PlayerStoreError::InsufficientFunds);
        }
        transaction.execute("INSERT OR IGNORE INTO player_owned_items (player_id, kind, type_id) VALUES (?1, ?2, ?3)", params![player.get(), item.kind.as_str(), item.type_id])?;
        transaction.commit()?;
        Ok(())
    }

    pub fn save_combat_emoji_set(
        &self,
        player: PlayerId,
        literal: &str,
    ) -> Result<(), PlayerStoreError> {
        self.connection.execute("INSERT INTO player_combat_emoji (player_id, native_literal) VALUES (?1, ?2) ON CONFLICT (player_id) DO UPDATE SET native_literal = excluded.native_literal", params![player.get(), literal])?;
        Ok(())
    }

    pub fn combat_emoji_set(&self, player: PlayerId) -> Result<String, PlayerStoreError> {
        self.load(player)?;
        Ok(self
            .connection
            .query_row(
                "SELECT native_literal FROM player_combat_emoji WHERE player_id = ?1",
                params![player.get()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn guide_progress(
        &self,
        player: PlayerId,
    ) -> Result<crate::guides::GuideProgress, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT guide_id, activated, completed FROM player_guides WHERE player_id = ?1 ORDER BY guide_id",
        )?;
        let rows = statement.query_map(params![player.get()], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?;
        let mut progress = crate::guides::GuideProgress::default();
        for row in rows {
            let (id, activated, completed) = row?;
            if activated {
                progress
                    .activate(id)
                    .map_err(|_| PlayerStoreError::InvalidGuide)?;
            }
            if completed {
                progress
                    .complete(id)
                    .map_err(|_| PlayerStoreError::InvalidGuide)?;
            }
        }
        Ok(progress)
    }

    pub fn record_guide_event(
        &self,
        player: PlayerId,
        id: u32,
        event: crate::guides::GuideEvent,
        text: &str,
    ) -> Result<(), PlayerStoreError> {
        use crate::guides::GuideEvent;
        if !crate::guides::supports_guide(id) {
            return Err(PlayerStoreError::InvalidGuide);
        }
        let started = matches!(event, GuideEvent::Started);
        let activated = matches!(event, GuideEvent::Activated);
        let completed = matches!(event, GuideEvent::Completed);
        let start_text = started.then_some(text);
        let completion_text = completed.then_some(text);
        self.connection.execute(
            "INSERT INTO player_guides (player_id, guide_id, started, activated, completed, start_text, completion_text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(player_id, guide_id) DO UPDATE SET
                 started = MAX(player_guides.started, excluded.started),
                 activated = MAX(player_guides.activated, excluded.activated),
                 completed = MAX(player_guides.completed, excluded.completed),
                 start_text = COALESCE(excluded.start_text, player_guides.start_text),
                 completion_text = COALESCE(excluded.completion_text, player_guides.completion_text)",
            params![player.get(), id, started, activated, completed, start_text, completion_text],
        )?;
        Ok(())
    }

    /// Apply the private-server all-trials-cleared policy atomically. Keep any
    /// higher stored star awards and leave stages outside the catalog untouched.
    pub fn initialize_private_trials(
        &mut self,
        player: PlayerId,
        catalog: &crate::stages::PrivateTrialCatalog,
    ) -> Result<(), PlayerStoreError> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare(
                "INSERT INTO player_stage_completions (player_id, stage_id, category, stars)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(player_id, stage_id) DO UPDATE SET
                     category = excluded.category,
                     stars = MAX(player_stage_completions.stars, excluded.stars)",
            )?;
            for record in catalog.records() {
                statement.execute(params![
                    player.get(),
                    record.stage_id,
                    record.category,
                    record.stars
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Every persisted stage completion of one player, ordered by stage id.
    pub fn stage_progress(
        &self,
        player: PlayerId,
    ) -> Result<crate::stages::StageProgress, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT stage_id, category, stars FROM player_stage_completions
             WHERE player_id = ?1 ORDER BY stage_id",
        )?;
        let rows = statement.query_map(params![player.get()], |row| {
            Ok(crate::stages::StageRecord {
                stage_id: row.get(0)?,
                category: row.get(1)?,
                stars: row.get(2)?,
            })
        })?;
        let records = rows.collect::<Result<Vec<_>, _>>()?;
        crate::stages::StageProgress::from_records(&records)
            .map_err(|_| PlayerStoreError::InvalidStage)
    }

    /// Store one authoritative stage clear. Returns `true` only when this is the
    /// player's first clear of that stage; repeats leave the row untouched, so
    /// stars are never added twice.
    pub fn record_stage_completion(
        &self,
        player: PlayerId,
        record: &crate::stages::StageRecord,
    ) -> Result<bool, PlayerStoreError> {
        if !crate::stages::supports_category(record.category) {
            return Err(PlayerStoreError::InvalidStage);
        }
        let inserted = self.connection.execute(
            "INSERT INTO player_stage_completions (player_id, stage_id, category, stars)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(player_id, stage_id) DO NOTHING",
            params![player.get(), record.stage_id, record.category, record.stars],
        )?;
        Ok(inserted == 1)
    }

    pub fn blueprints(
        &self,
        player: PlayerId,
        mode: u32,
    ) -> Result<Vec<crate::blueprints::BlueprintRecord>, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT blueprint_id, native_data FROM player_blueprints
             WHERE player_id = ?1 AND garage_mode = ?2 ORDER BY blueprint_id",
        )?;
        let rows = statement.query_map(params![player.get(), mode], |row| {
            Ok(crate::blueprints::BlueprintRecord {
                id: row.get(0)?,
                native_data: row.get(1)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(PlayerStoreError::Storage)
    }

    /// Newest saved blueprint in one garage mode across every account.
    ///
    /// The robot squad falls back to this record when the configured bot
    /// account has no selection, so a fresh deployment still fights with a
    /// real player-tuned vehicle instead of the server preset. SQLite stores
    /// rows in insertion order, and `save_blueprint` rewrites a slot with
    /// `ON CONFLICT DO UPDATE` (which keeps the original rowid), so the newest
    /// *new* slot wins over an older overwritten one.
    pub fn latest_blueprint(
        &self,
        mode: u32,
    ) -> Result<Option<(PlayerId, crate::blueprints::BlueprintRecord)>, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT player_id, blueprint_id, native_data FROM player_blueprints
             WHERE garage_mode = ?1 ORDER BY updated_at DESC, rowid DESC LIMIT 1",
        )?;
        let mut rows = statement.query(params![mode])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some((
            PlayerId::from_i64(row.get(0)?),
            crate::blueprints::BlueprintRecord {
                id: row.get(1)?,
                native_data: row.get(2)?,
            },
        )))
    }

    pub fn save_blueprint(
        &self,
        player: PlayerId,
        record: &crate::blueprints::BlueprintRecord,
    ) -> Result<(), PlayerStoreError> {
        if crate::fields::read_u32(&record.native_data).map(|(id, _)| id) != Some(record.id) {
            return Err(PlayerStoreError::InvalidBlueprint);
        }
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO player_blueprints
                 (player_id, blueprint_id, garage_mode, native_data, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(player_id, blueprint_id) DO UPDATE SET
                 garage_mode = excluded.garage_mode,
                 native_data = excluded.native_data,
                 updated_at = excluded.updated_at",
            params![
                player.get(),
                record.id,
                crate::blueprints::garage_mode(record.id),
                record.native_data,
                Self::now_millis()
            ],
        )?;
        transaction.execute(
            "DELETE FROM player_starter_blueprints WHERE player_id = ?1 AND blueprint_id = ?2",
            params![player.get(), record.id],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Save one owner-scoped map. A repeat under the same owner and name
    /// overwrites the blocks while keeping the original `created_at`.
    pub fn save_party_map(
        &self,
        owner: PlayerId,
        name: &str,
        scene_id: u32,
        blocks: &[u8],
    ) -> Result<(), PlayerStoreError> {
        if name.is_empty()
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
            || crate::arena::party_build::decode_blocks(blocks).is_err()
        {
            return Err(PlayerStoreError::InvalidPartyMap);
        }
        let now = Self::now_millis();
        self.connection.execute(
            "INSERT INTO party_maps
                 (owner_player_id, name, scene_id, blocks, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(owner_player_id, name) DO UPDATE SET
                 scene_id = excluded.scene_id,
                 blocks = excluded.blocks,
                 updated_at = excluded.updated_at",
            params![owner.get(), name, scene_id, blocks, now],
        )?;
        Ok(())
    }

    /// Load a map only when it belongs to `owner`; another player's row with
    /// the same name is invisible here.
    pub fn load_party_map(
        &self,
        owner: PlayerId,
        name: &str,
    ) -> Result<Option<PartyMapRecord>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT name, scene_id, blocks, created_at, updated_at
                 FROM party_maps WHERE owner_player_id = ?1 AND name = ?2",
                params![owner.get(), name],
                party_map_row,
            )
            .optional()
            .map_err(PlayerStoreError::from)
    }

    /// Latest map saved by `owner` for this scene, used when a creative room
    /// starts and the client has no explicit map-selection message.
    pub fn latest_party_map(
        &self,
        owner: PlayerId,
        scene_id: u32,
    ) -> Result<Option<PartyMapRecord>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT name, scene_id, blocks, created_at, updated_at
                 FROM party_maps
                 WHERE owner_player_id = ?1 AND scene_id = ?2
                 ORDER BY updated_at DESC, id DESC LIMIT 1",
                params![owner.get(), scene_id],
                party_map_row,
            )
            .optional()
            .map_err(PlayerStoreError::from)
    }

    /// Persist one party-editor record. The created timestamp survives a save.
    pub fn save_party_editor(&self, record: &PartyEditorRecord) -> Result<(), PlayerStoreError> {
        if record.name.is_empty()
            || record.name.chars().any(char::is_control)
            || record.introduction.chars().any(char::is_control)
        {
            return Err(PlayerStoreError::InvalidPartyEditor);
        }
        let owner =
            i64::try_from(record.owner).map_err(|_| PlayerStoreError::InvalidPartyEditor)?;
        let now = Self::now_millis();
        self.connection.execute(
            "INSERT INTO party_editors
                 (party_id, owner_player_id, name, introduction, common_config,
                  game_type_config, editor_match_type, scene_type, blocks, items,
                  created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
             ON CONFLICT(party_id) DO UPDATE SET
                 owner_player_id = excluded.owner_player_id,
                 name = excluded.name,
                 introduction = excluded.introduction,
                 common_config = excluded.common_config,
                 game_type_config = excluded.game_type_config,
                 editor_match_type = excluded.editor_match_type,
                 scene_type = excluded.scene_type,
                 blocks = excluded.blocks,
                 items = excluded.items,
                 updated_at = excluded.updated_at",
            params![
                i64::try_from(record.party_id).map_err(|_| PlayerStoreError::InvalidPartyEditor)?,
                owner,
                record.name,
                record.introduction,
                record.common_config,
                record.game_type_config,
                record.editor_match_type,
                record.scene_type,
                record.blocks,
                record.items,
                now
            ],
        )?;
        Ok(())
    }

    pub fn load_party_editor(
        &self,
        party_id: u64,
    ) -> Result<Option<PartyEditorRecord>, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT party_id, owner_player_id, name, introduction, common_config,
                        game_type_config, editor_match_type, scene_type, blocks, items,
                        created_at, updated_at
                 FROM party_editors WHERE party_id = ?1",
                params![i64::try_from(party_id).map_err(|_| PlayerStoreError::InvalidPartyEditor)?],
                party_editor_row,
            )
            .optional()
            .map_err(PlayerStoreError::from)
    }

    pub fn delete_party_editor(&self, party_id: u64) -> Result<(), PlayerStoreError> {
        self.connection.execute(
            "DELETE FROM party_editors WHERE party_id = ?1",
            params![i64::try_from(party_id).map_err(|_| PlayerStoreError::InvalidPartyEditor)?],
        )?;
        Ok(())
    }

    pub fn party_editor_ids(&self, owner: PlayerId) -> Result<Vec<u64>, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT party_id FROM party_editors WHERE owner_player_id = ?1 ORDER BY party_id",
        )?;
        let rows = statement.query_map(params![owner.get()], |row| row.get::<_, i64>(0))?;
        rows.map(|row| {
            let value = row?;
            u64::try_from(value).map_err(|_| {
                PlayerStoreError::Storage(rusqlite::Error::IntegralValueOutOfRange(0, value))
            })
        })
        .collect()
    }

    pub fn next_party_editor_id(&self) -> Result<u64, PlayerStoreError> {
        let next: i64 = self.connection.query_row(
            "SELECT COALESCE(MAX(party_id), 0) + 1 FROM party_editors",
            [],
            |row| row.get(0),
        )?;
        u64::try_from(next).map_err(|_| PlayerStoreError::InvalidPartyEditor)
    }

    /// Insert the server's original preset and its provenance atomically.
    /// Only an untouched server-owned starter slot follows the current template.
    pub fn seed_starter_blueprint(
        &self,
        player: PlayerId,
        record: &crate::blueprints::BlueprintRecord,
    ) -> Result<(), PlayerStoreError> {
        if crate::fields::read_u32(&record.native_data).map(|(id, _)| id) != Some(record.id) {
            return Err(PlayerStoreError::InvalidBlueprint);
        }
        let transaction = self.connection.unchecked_transaction()?;
        let inserted = transaction.execute("INSERT OR IGNORE INTO player_blueprints (player_id, blueprint_id, garage_mode, native_data) VALUES (?1, ?2, ?3, ?4)", params![player.get(), record.id, crate::blueprints::garage_mode(record.id), record.native_data])?;
        if inserted != 0 {
            transaction.execute(
                "INSERT INTO player_starter_blueprints (player_id, blueprint_id) VALUES (?1, ?2)",
                params![player.get(), record.id],
            )?;
        } else if record.id == crate::arena::STARTER_BLUEPRINT_ID {
            transaction.execute(
                "UPDATE player_blueprints SET native_data = ?3
                 WHERE player_id = ?1 AND blueprint_id = ?2 AND updated_at = 0
                   AND native_data <> ?3 AND EXISTS (
                     SELECT 1 FROM player_starter_blueprints
                     WHERE player_id = ?1 AND blueprint_id = ?2
                   )",
                params![player.get(), record.id, record.native_data],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn is_starter_blueprint(
        &self,
        player: PlayerId,
        blueprint_id: u32,
    ) -> Result<bool, PlayerStoreError> {
        self.load(player)?;
        Ok(self.connection.query_row("SELECT EXISTS(SELECT 1 FROM player_starter_blueprints WHERE player_id = ?1 AND blueprint_id = ?2)", params![player.get(), blueprint_id], |row| row.get(0))?)
    }

    pub fn set_garage_core(
        &self,
        player: PlayerId,
        garage_type: u32,
        block_type: u32,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        self.connection.execute(
            "INSERT INTO player_garage_cores (player_id, garage_type, block_type) VALUES (?1, ?2, ?3)
             ON CONFLICT (player_id, garage_type) DO UPDATE SET block_type = excluded.block_type",
            params![player.get(), garage_type, block_type],
        )?;
        Ok(())
    }

    pub fn garage_cores(&self, player: PlayerId) -> Result<Vec<(u32, u32)>, PlayerStoreError> {
        self.load(player)?;
        let mut statement = self.connection.prepare(
            "SELECT garage_type, block_type FROM player_garage_cores WHERE player_id = ?1 ORDER BY garage_type",
        )?;
        let rows =
            statement.query_map(params![player.get()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn set_game_init_core(
        &self,
        player: PlayerId,
        game_type: &str,
        block_type: u32,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        self.connection.execute(
            "INSERT INTO player_game_init_cores (player_id, game_type, block_type) VALUES (?1, ?2, ?3)
             ON CONFLICT (player_id, game_type) DO UPDATE SET block_type = excluded.block_type",
            params![player.get(), game_type, block_type],
        )?;
        Ok(())
    }

    pub fn game_init_cores(
        &self,
        player: PlayerId,
    ) -> Result<Vec<(String, u32)>, PlayerStoreError> {
        self.load(player)?;
        let mut statement = self.connection.prepare(
            "SELECT game_type, block_type FROM player_game_init_cores WHERE player_id = ?1 ORDER BY game_type",
        )?;
        let rows =
            statement.query_map(params![player.get()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn selected_blueprint(
        &self,
        player: PlayerId,
        mode: u32,
    ) -> Result<Option<u32>, PlayerStoreError> {
        self.load(player)?;
        Ok(self.connection.query_row("SELECT selected.blueprint_id FROM player_selected_blueprints selected JOIN player_blueprints blueprint ON blueprint.player_id = selected.player_id AND blueprint.blueprint_id = selected.blueprint_id AND blueprint.garage_mode = selected.garage_mode WHERE selected.player_id = ?1 AND selected.garage_mode = ?2", params![player.get(), mode], |row| row.get(0)).optional()?)
    }

    pub fn select_blueprint(
        &self,
        player: PlayerId,
        mode: u32,
        blueprint_id: u32,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        let changed = self.connection.execute("INSERT INTO player_selected_blueprints (player_id, garage_mode, blueprint_id) SELECT player_id, garage_mode, blueprint_id FROM player_blueprints WHERE player_id = ?1 AND garage_mode = ?2 AND blueprint_id = ?3 ON CONFLICT (player_id, garage_mode) DO UPDATE SET blueprint_id = excluded.blueprint_id", params![player.get(), mode, blueprint_id])?;
        if changed == 0 {
            return Err(PlayerStoreError::InvalidBlueprint);
        }
        Ok(())
    }

    pub fn active_combat_blueprint(
        &self,
        player: PlayerId,
    ) -> Result<Option<u32>, PlayerStoreError> {
        self.load(player)?;
        Ok(self.connection.query_row("SELECT active.blueprint_id FROM player_active_combat_blueprints active JOIN player_blueprints blueprint ON blueprint.player_id = active.player_id AND blueprint.blueprint_id = active.blueprint_id WHERE active.player_id = ?1 AND blueprint.garage_mode IN (17, 4, 1, 18, 10, 5)", params![player.get()], |row| row.get(0)).optional()?)
    }

    pub fn select_combat_blueprint(
        &self,
        player: PlayerId,
        blueprint_id: u32,
    ) -> Result<(), PlayerStoreError> {
        self.load(player)?;
        let changed = self.connection.execute("INSERT INTO player_active_combat_blueprints (player_id, blueprint_id) SELECT player_id, blueprint_id FROM player_blueprints WHERE player_id = ?1 AND blueprint_id = ?2 AND garage_mode IN (17, 4, 1, 18, 10, 5) ON CONFLICT (player_id) DO UPDATE SET blueprint_id = excluded.blueprint_id", params![player.get(), blueprint_id])?;
        if changed == 0 {
            return Err(PlayerStoreError::InvalidBlueprint);
        }
        Ok(())
    }

    /// Blueprint id for one garage slot, cloning the player's active combat
    /// blueprint into that slot when it is still empty.
    ///
    /// Every match type queries its own garage mode (`1258`). A player who only
    /// ever built in the starter garage gets an empty list there, the client
    /// has no car to spawn and the hero never receives a tank body.
    pub fn ensure_garage_blueprint(
        &self,
        player: PlayerId,
        mode: u32,
    ) -> Result<Option<u32>, PlayerStoreError> {
        // Only the garages the original client accepts as combat selections
        // clone a car; display-only garages keep their real (empty) list.
        const COMBAT_GARAGE_MODES: [u32; 6] = [1, 4, 5, 10, 17, 18];
        if !COMBAT_GARAGE_MODES.contains(&mode) {
            return self.selected_blueprint(player, mode);
        }
        let existing = self.blueprints(player, mode)?;
        if let Some(record) = existing.first() {
            if let Some(selected) = self.selected_blueprint(player, mode)? {
                return Ok(Some(selected));
            }
            self.select_blueprint(player, mode, record.id)?;
            return Ok(Some(record.id));
        }
        let source_id = match self.active_combat_blueprint(player)? {
            Some(id) => id,
            None => match self.connection.query_row(
                "SELECT blueprint_id FROM player_blueprints WHERE player_id = ?1
                 ORDER BY blueprint_id LIMIT 1",
                params![player.get()],
                |row| row.get(0),
            ) {
                Ok(id) => id,
                Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                Err(error) => return Err(PlayerStoreError::Storage(error)),
            },
        };
        let source = self
            .blueprints(player, crate::blueprints::garage_mode(source_id))?
            .into_iter()
            .find(|record| record.id == source_id)
            .ok_or(PlayerStoreError::InvalidBlueprint)?;
        let mut plan = crate::blueprint_codec::decode_static_blueprint(&source.native_data)
            .map_err(|_| PlayerStoreError::InvalidBlueprint)?;
        plan.id = mode.saturating_mul(100).saturating_add(1);
        let record = crate::blueprints::BlueprintRecord {
            id: plan.id,
            native_data: crate::trial_messages::encode_blueprint_static_data(&plan)
                .map_err(|_| PlayerStoreError::InvalidBlueprint)?,
        };
        self.save_blueprint(player, &record)?;
        self.select_blueprint(player, mode, record.id)?;
        Ok(Some(record.id))
    }

    /// Persist the client's reported preferences, isolated by its bound player.
    pub fn save_game_settings(
        &mut self,
        id: PlayerId,
        settings: &[(String, i32)],
    ) -> Result<(), PlayerStoreError> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare(
                "INSERT INTO player_game_settings (player_id, name, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT (player_id, name) DO UPDATE SET value = excluded.value",
            )?;
            for (name, value) in settings {
                statement.execute(params![id.get(), name, value])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn game_settings(&self, id: PlayerId) -> Result<Vec<(String, i32)>, PlayerStoreError> {
        let mut statement = self.connection.prepare(
            "SELECT name, value FROM player_game_settings WHERE player_id = ?1 ORDER BY name",
        )?;
        let rows = statement.query_map(params![id.get()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Insert a player and return its id plus the freshly generated credential
    /// exactly once. The credential is stored as raw bytes.
    pub fn create_player(
        &self,
        name: &str,
    ) -> Result<(PlayerId, PlayerCredential), PlayerStoreError> {
        let credential = PlayerCredential::generate()?;
        self.connection.execute(
            "INSERT INTO players (name, credential, enabled, created_at) VALUES (?1, ?2, 1, ?3)",
            params![
                name,
                credential.as_bytes().as_slice(),
                Self::now_millis() / 1000
            ],
        )?;
        Ok((PlayerId(self.connection.last_insert_rowid()), credential))
    }

    /// Verify a player's own credential first, then the enabled flag, using a
    /// single row read so a concurrent disable cannot slip through.
    pub fn authenticate(
        &self,
        id: PlayerId,
        credential: &PlayerCredential,
    ) -> Result<Player, PlayerStoreError> {
        let row: Option<PlayerRow> = self
            .connection
            .query_row(
                "SELECT id, name, enabled, credential FROM players WHERE id = ?1",
                params![id.get()],
                |row| {
                    Ok(PlayerRow {
                        id: PlayerId(row.get::<_, i64>(0)?),
                        name: row.get::<_, String>(1)?,
                        enabled: row.get::<_, i64>(2)? != 0,
                        credential: row.get::<_, Vec<u8>>(3)?,
                    })
                },
            )
            .optional()?;

        let Some(row) = row else {
            return Err(PlayerStoreError::InvalidCredential);
        };
        if row.credential.as_slice() != credential.as_bytes().as_slice() {
            return Err(PlayerStoreError::InvalidCredential);
        }
        if !row.enabled {
            return Err(PlayerStoreError::PlayerDisabled);
        }
        Ok(Player {
            id: row.id,
            name: row.name,
            enabled: row.enabled,
        })
    }

    /// Register one QQ mailbox account. Repeated registration of the same
    /// mailbox is refused before a second player row is written.
    pub fn register_account(
        &mut self,
        email: &str,
        password: &str,
        created_at: u64,
    ) -> Result<Player, PlayerStoreError> {
        self.register_account_with_invite(email, password, created_at, None)
    }

    pub(crate) fn register_account_with_invite(
        &mut self,
        email: &str,
        password: &str,
        created_at: u64,
        invite: Option<&str>,
    ) -> Result<Player, PlayerStoreError> {
        let email = email.trim().to_ascii_lowercase();
        let number = qq_number(&email).ok_or(PlayerStoreError::InvalidAccount)?;
        check_password(password)?;
        // Reject unusable invitations before spending time on password hashing.
        // The transaction below must still recheck access and single-use status.
        match invite {
            Some(code) if crate::registration_invites::available_id(&self.connection, code)?.is_none() => {
                return Err(PlayerStoreError::InvalidRegistrationInvite);
            }
            None if !crate::registration_invites::registration_allowed(&self.connection)? => {
                return Err(PlayerStoreError::RegistrationInviteRequired);
            }
            _ => {}
        }
        let password_hash = hash_password(password)?;
        let created_at =
            i64::try_from(created_at).map_err(|_| PlayerStoreError::InvalidAccountRequest)?;
        let transaction = self.connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if invite.is_none() && !crate::registration_invites::registration_allowed(&transaction)? {
            return Err(PlayerStoreError::RegistrationInviteRequired);
        }
        let exists = transaction
            .query_row(
                "SELECT 1 FROM player_accounts WHERE email = ?1",
                params![email],
                |_| Ok(()),
            )
            .optional()?;
        if exists.is_some() {
            return Err(PlayerStoreError::AccountExists);
        }
        let invite_id = if let Some(code) = invite {
            Some(crate::registration_invites::available_id(&transaction, code)?
                .ok_or(PlayerStoreError::InvalidRegistrationInvite)?)
        } else {
            None
        };
        let player = insert_account(&transaction, &email, number, &password_hash, created_at)?;
        if let Some(invite_id) = invite_id {
            crate::registration_invites::consume(&transaction, invite_id, player.id.get(), created_at)?;
        }
        transaction.commit()?;
        Ok(player)
    }

    /// Retrieve the stored credential for a player.
    pub fn player_credential(&self, id: PlayerId) -> Result<PlayerCredential, PlayerStoreError> {
        let bytes: Vec<u8> = self
            .connection
            .query_row(
                "SELECT credential FROM players WHERE id = ?1",
                params![id.get()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(PlayerStoreError::NotFound)?;
        if bytes.len() != 32 {
            return Err(PlayerStoreError::InvalidCredential);
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&bytes);
        Ok(PlayerCredential::from_bytes(arr))
    }

    /// Seed developer accounts idempotently. Existing accounts remain completely unchanged.
    pub fn seed_accounts(
        &mut self,
        accounts: &[(&str, &str)],
        created_at: u64,
    ) -> Result<usize, PlayerStoreError> {
        let created_at =
            i64::try_from(created_at).map_err(|_| PlayerStoreError::InvalidAccountRequest)?;
        let transaction = self.connection.transaction()?;
        let mut created_count = 0;
        for &(email, password) in accounts {
            let email = email.trim().to_ascii_lowercase();
            check_general_email(&email)?;
            check_login_password(password)?;
            let exists = transaction
                .query_row(
                    "SELECT 1 FROM player_accounts WHERE email = ?1",
                    params![email],
                    |_| Ok(()),
                )
                .optional()?;
            if exists.is_some() {
                continue;
            }
            let name = email
                .split_once('@')
                .map(|(local, _)| local)
                .unwrap_or(&email);
            let password_hash = hash_password(password)?;
            insert_account(&transaction, &email, name, &password_hash, created_at)?;
            created_count += 1;
        }
        transaction.commit()?;
        Ok(created_count)
    }

    /// Verify a mailbox account. Unknown mailboxes and wrong passwords share
    /// one error so the reply never tells which half was wrong.
    pub fn login_account(&self, email: &str, password: &str) -> Result<Player, PlayerStoreError> {
        let email = email.trim().to_ascii_lowercase();
        check_general_email(&email)?;
        check_login_password(password)?;
        let row: Option<(PlayerId, String, bool, String)> = self
            .connection
            .query_row(
                "SELECT p.id, p.name, p.enabled, a.password_hash
                   FROM player_accounts a JOIN players p ON p.id = a.player_id
                  WHERE a.email = ?1",
                params![email],
                |row| {
                    Ok((
                        PlayerId(row.get(0)?),
                        row.get(1)?,
                        row.get::<_, i64>(2)? != 0,
                        row.get(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, name, enabled, password_hash)) = row else {
            return Err(PlayerStoreError::InvalidCredentials);
        };
        if !verify_password(&password_hash, password)? {
            return Err(PlayerStoreError::InvalidCredentials);
        }
        if !enabled {
            return Err(PlayerStoreError::PlayerDisabled);
        }
        Ok(Player { id, name, enabled })
    }

    /// Load a player record for management views.
    pub fn load(&self, id: PlayerId) -> Result<Player, PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT id, name, enabled FROM players WHERE id = ?1",
                params![id.get()],
                |row| {
                    Ok(Player {
                        id: PlayerId(row.get::<_, i64>(0)?),
                        name: row.get::<_, String>(1)?,
                        enabled: row.get::<_, i64>(2)? != 0,
                    })
                },
            )
            .optional()?
            .ok_or(PlayerStoreError::NotFound)
    }

    /// Rename a player.
    pub fn rename(&self, id: PlayerId, name: &str) -> Result<(), PlayerStoreError> {
        let changed = self.connection.execute(
            "UPDATE players SET name = ?1 WHERE id = ?2",
            params![name, id.get()],
        )?;
        if changed == 0 {
            return Err(PlayerStoreError::NotFound);
        }
        Ok(())
    }

    /// Disable a player; disabled players cannot authenticate.
    pub fn disable(&self, id: PlayerId) -> Result<(), PlayerStoreError> {
        let changed = self.connection.execute(
            "UPDATE players SET enabled = 0 WHERE id = ?1",
            params![id.get()],
        )?;
        if changed == 0 {
            return Err(PlayerStoreError::NotFound);
        }
        Ok(())
    }

    /// Enable a player; re-enables a previously disabled local player.
    pub fn enable(&self, id: PlayerId) -> Result<(), PlayerStoreError> {
        let changed = self.connection.execute(
            "UPDATE players SET enabled = 1 WHERE id = ?1",
            params![id.get()],
        )?;
        if changed == 0 {
            return Err(PlayerStoreError::NotFound);
        }
        Ok(())
    }

    /// Stable-paged management view ordered by ascending id.
    pub fn list_players(&self, offset: u32, limit: u32) -> Result<Vec<Player>, PlayerStoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, name, enabled FROM players ORDER BY id LIMIT ?1 OFFSET ?2")?;
        let rows = statement.query_map(params![limit, offset], |row| {
            Ok(Player {
                id: PlayerId(row.get::<_, i64>(0)?),
                name: row.get::<_, String>(1)?,
                enabled: row.get::<_, i64>(2)? != 0,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// `(total, enabled)` player counts for the admin status summary.
    pub fn player_counts(&self) -> Result<(u64, u64), PlayerStoreError> {
        self.connection
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(enabled = 1), 0) FROM players",
                [],
                |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64)),
            )
            .map_err(PlayerStoreError::from)
    }
}


