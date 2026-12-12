//! Admin-backed data the original client can actually consume.
//!
//! One extra SQLite connection to the running server database. The admin
//! tables (`admin_shop_items`, `admin_activities`, `admin_notices`,
//! `admin_reports`) are written by the management backend; this module only
//! reads them and owns its own bookkeeping tables (stock sold, activity
//! progress, mailbox, room invites). No static product list is produced here.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use crate::admin_store::{self, StoreError};
use crate::catalog::{Catalog, CatalogItem};
use crate::fields::{self, FieldError};
use crate::wire;

/// Requirement 22 is served over the original private-chat frames: `1610`
/// request, `614` own echo, `615` receive, with the group's reserved u64 id in
/// `tgt_guid`/`src_guid`; the directory rides `c_player_data(1502)`'s JSON
/// field under `__groups__`. The client side is `client/local_group_chat.py`.
pub const GROUP_CHAT_STATUS: &str =
    "native group chat via 1610/614/615 + c_player_data(1502) __groups__";

/// Read the group-chat outbox written by the admin backend. The live runtime
/// consumes these as delivery triggers; this reader stays available for
/// diagnostics without converting them into lobby chat.
pub fn group_outbox_pending(dir: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(dir.join("group-outbox.jsonl")) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// A pending room invite stops being acceptable after this long.
pub const INVITE_TTL_SECONDS: i64 = 120;

pub const C_ACTIVITY_DATA: u16 = 1641;
pub const C_ACTIVITY_OP_REQUEST: u16 = 1662;
pub const C_SHOP_GIFT_BUY_RESULT: u16 = 1663;
pub const C_FORMAL_MAIL_LIST: u16 = 710;
pub const C_FORMAL_MAIL_DEL: u16 = 712;
pub const C_FORMAL_MAIL_EXTRACT: u16 = 713;
pub const C_FORMAL_MAIL_EXTRACT_ALL: u16 = 714;
pub const C_BUY_RESULT: u16 = 590;
pub const C_ADD_ANNOUNCE: u16 = 720;
pub const C_UPLOAD_SCREENSHOT_REPORT: u16 = 2145;
pub const C_MOMENTS_RETURN_MY_NOTICE: u16 = 3115;
pub const C_ROOM_INVITE_PLAYER: u16 = 1437;
pub const C_ROOM_INVITE_REFUSE: u16 = 1439;
pub const C_EDITOR_ROOM_INVITE_PLAYER: u16 = 1442;

/// Private-server result codes carried by `c_buy_result`. Zero means success;
/// the native client keeps the specific reason in this byte-sized result.
pub const BUY_RESULT_INSUFFICIENT_FUNDS: u8 = 1;
pub const BUY_RESULT_OUT_OF_STOCK: u8 = 2;
pub const BUY_RESULT_UNKNOWN_ITEM: u8 = 3;
pub const BUY_RESULT_DUPLICATE_ITEM: u8 = 4;
pub const BUY_RESULT_DISABLED_ITEM: u8 = 5;
pub const BUY_RESULT_LIMIT_REACHED: u8 = 6;
pub const BUY_RESULT_UNSUPPORTED_CURRENCY: u8 = 7;
pub const BUY_RESULT_UNSUPPORTED_GIFT: u8 = 8;
pub const BUY_RESULT_INVALID_SELECTION: u8 = 9;
pub const BUY_RESULT_GIFT_STORAGE: u8 = 10;

#[derive(Debug)]
pub enum ClientError {
    Storage(rusqlite::Error),
    Store(StoreError),
    Field(FieldError),
    OutOfStock,
    UnknownItem,
    InsufficientFunds,
    DuplicateItem,
    Disabled,
    NotEligible,
    AlreadyClaimed,
    NotFound,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Storage(_) => "client data storage error",
            Self::Store(_) => "admin store error",
            Self::Field(_) => "client message field error",
            Self::OutOfStock => "shop item is out of stock",
            Self::UnknownItem => "unknown client shop item",
            Self::InsufficientFunds => "insufficient account balance",
            Self::DuplicateItem => "the same shop row was requested more than once",
            Self::Disabled => "shop item is disabled",
            Self::NotEligible => "activity conditions are not met",
            Self::AlreadyClaimed => "reward already claimed",
            Self::NotFound => "record not found",
        })
    }
}

impl std::error::Error for ClientError {}

impl From<rusqlite::Error> for ClientError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<StoreError> for ClientError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<FieldError> for ClientError {
    fn from(error: FieldError) -> Self {
        Self::Field(error)
    }
}

impl ClientError {
    /// Native 590 outcome byte. Unknown storage/protocol failures stay unknown
    /// so the client never receives a fabricated success reason.
    pub fn buy_result_code(&self) -> u8 {
        match self {
            Self::InsufficientFunds => BUY_RESULT_INSUFFICIENT_FUNDS,
            Self::OutOfStock => BUY_RESULT_OUT_OF_STOCK,
            Self::DuplicateItem => BUY_RESULT_DUPLICATE_ITEM,
            Self::Disabled => BUY_RESULT_DISABLED_ITEM,
            _ => BUY_RESULT_UNKNOWN_ITEM,
        }
    }
}

fn message(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("constant original message id")
}

fn count(out: &mut Vec<u8>, length: usize) -> Result<(), FieldError> {
    if length >= 0x8000_0000 {
        return Err(FieldError::ArrayTooLong);
    }
    out.extend(fields::encode_uleb32(length));
    Ok(())
}

fn string(out: &mut Vec<u8>, value: &str) -> Result<(), FieldError> {
    out.extend(fields::encode_string(value.as_bytes())?);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShopEntry {
    pub id: i64,
    pub name: String,
    pub item_type: String,
    pub enabled: bool,
    pub price: u64,
    /// `star_coins` (cash) or `raw_stones` (gem).
    pub currency: String,
    pub stock: Option<u64>,
    pub sold: u64,
    pub type_ids: Vec<u32>,
    /// Optional virtual grant instead of a catalog item.
    pub grant_currency: Option<(String, u64)>,
    /// Non-admin original seed row: `(slot, rotation)`.
    pub original_rotation: Option<(u32, u32)>,
    /// Original catalog products are one-shot purchases per player.
    pub unique: bool,
}

impl ShopEntry {
    pub fn available(&self) -> bool {
        self.stock.is_none_or(|stock| self.sold < stock)
    }
}

/// Request identifiers are echoed to the client; granted identifiers are the
/// newly inserted inventory records that need an immediate client sync.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShopPurchase {
    pub requested_type_ids: Vec<u32>,
    pub granted_type_ids: Vec<u32>,
}

fn shop_entry_in_rotation(
    entry: &ShopEntry,
    selection: crate::players::OriginalShopSelection,
) -> bool {
    match entry.original_rotation {
        None => true,
        Some((_, rotation)) => match entry.item_type.as_str() {
            "featured" => rotation as usize == selection.weekly_index,
            "daily" => rotation as usize == selection.daily_index,
            _ => false,
        },
    }
}

fn shop_group_matches(item_type: &str, shop_type: Option<u8>) -> bool {
    match shop_type {
        None => true,
        Some(0) => item_type == "limited",
        Some(1) => item_type == "featured",
        Some(2) => item_type != "limited" && item_type != "featured",
        Some(_) => false,
    }
}

fn original_shop_rotation(payload: &Value) -> Option<(u32, u32)> {
    if payload.get("source").and_then(Value::as_str) != Some("original_shop_loop") {
        return None;
    }
    let slot = payload
        .get("original_slot")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())?;
    let rotation = payload
        .get("original_rotation")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())?;
    Some((slot, rotation))
}

struct BuiltinShopEntry {
    id: i64,
    shop_type: u8,
    type_ids: Vec<u32>,
    price: crate::players::OriginalShopPrice,
}

fn builtin_shop_entries(now: i64) -> Vec<BuiltinShopEntry> {
    let (selection, daily, featured) = crate::players::original_shop_for_time(now);
    let mut entries = Vec::with_capacity(daily.len() + featured.len());
    for (slot, goods) in daily.into_iter().enumerate() {
        let Some(price) = crate::players::original_shop_price(&goods.type_ids) else {
            continue;
        };
        entries.push(BuiltinShopEntry {
            id: -1_000_000 - (slot as i64 * 1_000) - selection.daily_index as i64,
            shop_type: 2,
            type_ids: goods.type_ids,
            price,
        });
    }
    for (slot, goods) in featured.into_iter().enumerate() {
        let Some(price) = crate::players::original_shop_price(&goods.type_ids) else {
            continue;
        };
        entries.push(BuiltinShopEntry {
            id: -2_000_000 - (slot as i64 * 1_000) - selection.weekly_index as i64,
            shop_type: 1,
            type_ids: goods.type_ids,
            price,
        });
    }
    entries
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShopLayout {
    pub daily: Vec<crate::economy_messages::ShopGoods>,
    pub featured: Vec<crate::economy_messages::ShopGoods>,
    pub featured_price: Vec<crate::economy_messages::ShopGoods>,
    pub limited: Vec<crate::economy_messages::ShopGoods>,
    pub limited_price: Vec<crate::economy_messages::ShopGoods>,
    pub limited_count_time: Vec<u32>,
    pub limited_name_desc: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityView {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub event: String,
    pub target: u64,
    pub mode: Option<u16>,
    pub client_acti_id: Option<u32>,
    pub rewards: Value,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub progress: u64,
    pub claimed: bool,
}

impl ActivityView {
    pub fn open(&self, now: i64) -> bool {
        self.starts_at.is_none_or(|start| start <= now) && self.ends_at.is_none_or(|end| now < end)
    }
    pub fn complete(&self) -> bool {
        self.target > 0 && self.progress >= self.target
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeView {
    pub id: i64,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub rewards: Value,
    pub published_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rewards {
    pub star_coins: u64,
    pub raw_stones: u64,
    pub items: BTreeMap<u32, u32>,
}

impl Rewards {
    pub fn is_empty(&self) -> bool {
        self.star_coins == 0 && self.raw_stones == 0 && self.items.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailRow {
    pub mail_id: u32,
    pub mail_type: u32,
    pub send_ts: u32,
    pub is_read: bool,
    pub is_extracted: bool,
    pub js_dat: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailExtract {
    pub mail_id: u32,
    pub rewards: Rewards,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteRow {
    pub session_id: u64,
    pub inviter: u64,
    pub inviter_name: String,
    pub target: u64,
    pub room_id: u64,
    pub seat: u64,
    pub match_type: u64,
    pub created_at: i64,
    pub status: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS client_shop_sold (
    item_id INTEGER PRIMARY KEY,
    sold    INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS client_shop_purchases (
    player_id    INTEGER NOT NULL,
    item_id      INTEGER NOT NULL,
    purchased_at INTEGER NOT NULL,
    PRIMARY KEY (player_id, item_id)
);
CREATE TABLE IF NOT EXISTS client_activity_progress (
    player_id   INTEGER NOT NULL,
    activity_id INTEGER NOT NULL,
    progress    INTEGER NOT NULL DEFAULT 0,
    claimed     INTEGER NOT NULL DEFAULT 0,
    updated_at  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (player_id, activity_id)
);
CREATE TABLE IF NOT EXISTS client_mail (
    mail_id      INTEGER PRIMARY KEY AUTOINCREMENT,
    player_id    INTEGER NOT NULL,
    notice_id    INTEGER,
    mail_type    INTEGER NOT NULL DEFAULT 0,
    send_ts      INTEGER NOT NULL,
    is_read      INTEGER NOT NULL DEFAULT 0,
    is_extracted INTEGER NOT NULL DEFAULT 0,
    js_dat       TEXT NOT NULL,
    UNIQUE (player_id, notice_id)
);
CREATE TABLE IF NOT EXISTS client_room_invites (
    invite_session_id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind          TEXT NOT NULL DEFAULT 'room',
    inviter_id    INTEGER NOT NULL,
    inviter_name  TEXT NOT NULL,
    target_id     INTEGER NOT NULL,
    room_id       INTEGER NOT NULL,
    seat          INTEGER NOT NULL DEFAULT 0,
    match_type    INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    status        TEXT NOT NULL DEFAULT 'pending',
    responded_at  INTEGER
);
";

/// Client-facing data service. Owns one SQLite connection to the server DB.
pub struct ClientData {
    connection: Connection,
}

impl ClientData {
    pub fn open(path: &Path) -> Result<Self, ClientError> {
        let connection = Connection::open(path)?;
        connection.execute_batch(SCHEMA)?;
        // The backend normally creates these; the game runtime may start
        // first, so the same additive schema is applied here.
        admin_store::ensure_schema(&connection)?;
        Ok(Self { connection })
    }

    fn table_exists(&self, name: &str) -> Result<bool, ClientError> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    // ------------------------------------------------------------- shop ----

    fn load_shop_entries(&self, enabled_only: bool) -> Result<Vec<ShopEntry>, ClientError> {
        if !self.table_exists("admin_shop_items")? {
            return Ok(Vec::new());
        }
        let sql = if enabled_only {
            "SELECT id, name, item_type, enabled, price, currency, stock, payload
               FROM admin_shop_items WHERE enabled = 1 ORDER BY id"
        } else {
            "SELECT id, name, item_type, enabled, price, currency, stock, payload
               FROM admin_shop_items ORDER BY id"
        };
        let mut statement = self.connection.prepare(sql)?;
        let rows = statement.query_map([], |row| {
            let payload: String = row.get(7)?;
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<i64>>(6)?,
                payload,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, name, item_type, enabled, price, currency, stock, payload) = row?;
            let payload: Value = serde_json::from_str(&payload)
                .map_err(|_| ClientError::Store(StoreError::Invalid("shop payload JSON")))?;
            let original_rotation = original_shop_rotation(&payload);
            let unique = payload.get("unique").and_then(Value::as_bool) == Some(true);
            let currency = admin_store::canonical_shop_currency(&currency)
                .ok_or(ClientError::Store(StoreError::Invalid("shop currency")))?;
            let payload = admin_store::normalize_shop_payload(&payload)?;
            let price = u64::try_from(price)
                .ok()
                .filter(|price| *price <= i32::MAX as u64)
                .ok_or(ClientError::Store(StoreError::Invalid("shop price")))?;
            if stock.is_some_and(|stock| stock < 0) {
                return Err(ClientError::Store(StoreError::Invalid("shop stock")));
            }
            let sold: i64 = self
                .connection
                .query_row(
                    "SELECT sold FROM client_shop_sold WHERE item_id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let sold = u64::try_from(sold)
                .map_err(|_| ClientError::Store(StoreError::Invalid("shop sold count")))?;
            let stock = stock
                .map(|stock| {
                    u64::try_from(stock)
                        .map_err(|_| ClientError::Store(StoreError::Invalid("shop stock")))
                })
                .transpose()?;
            entries.push(ShopEntry {
                id,
                name,
                item_type,
                enabled,
                price,
                currency: currency.to_owned(),
                stock,
                sold,
                type_ids: payload.type_ids,
                grant_currency: payload
                    .grant_currency
                    .zip(payload.grant_amount)
                    .map(|(currency, amount)| (currency.to_owned(), amount)),
                original_rotation,
                unique,
            });
        }
        Ok(entries)
    }

    pub fn shop_entries(&self) -> Result<Vec<ShopEntry>, ClientError> {
        let entries = self.load_shop_entries(true)?;
        if !entries.is_empty() {
            return Ok(entries);
        }
        // Login and post-purchase callers use emptiness only as a signal to
        // issue 1631. Keep one marker without baking the current clock into the
        // layout; `shop_layout(now)` builds the loop for its explicit time.
        Ok(vec![ShopEntry {
            id: 0,
            name: "original shop rotation".to_owned(),
            item_type: String::new(),
            enabled: true,
            price: 0,
            currency: "star_coins".to_owned(),
            stock: None,
            sold: 0,
            type_ids: Vec::new(),
            grant_currency: None,
            original_rotation: None,
            unique: false,
        }])
    }

    /// Group enabled products into the five native `shop_goods_data` rows.
    pub fn shop_layout(&self, now: i64) -> Result<ShopLayout, ClientError> {
        let (selection, builtin_daily, builtin_featured) =
            crate::players::original_shop_for_time(now);
        let mut layout = ShopLayout::default();
        let mut featured_index = 0u32;
        let mut daily_index = 0u32;
        let mut limited_index = 0u32;
        let end_time = now.saturating_add(7 * 86_400).min(i64::from(u32::MAX)) as u32;
        for entry in self.shop_entries()? {
            if entry.type_ids.is_empty() {
                continue;
            }
            if !shop_entry_in_rotation(&entry, selection) {
                continue;
            }
            let goods = crate::economy_messages::ShopGoods {
                index: 0,
                type_ids: entry.type_ids.clone(),
            };
            let price = crate::economy_messages::ShopGoods {
                index: 0,
                type_ids: vec![u32::try_from(entry.price).unwrap_or(u32::MAX)],
            };
            match entry.item_type.as_str() {
                "featured" => {
                    let mut goods = goods;
                    goods.index = featured_index;
                    layout.featured.push(goods);
                    if entry.price > 0 {
                        let mut price = price;
                        price.index = featured_index;
                        layout.featured_price.push(price);
                    }
                    featured_index += 1;
                }
                "limited" => {
                    if !entry.available() {
                        continue;
                    }
                    let mut goods = goods;
                    goods.index = limited_index;
                    layout.limited.push(goods);
                    if entry.price > 0 {
                        let mut price = price;
                        price.index = limited_index;
                        layout.limited_price.push(price);
                    }
                    layout.limited_count_time.push(end_time);
                    layout.limited_name_desc.push(entry.name.clone());
                    limited_index += 1;
                }
                _ => {
                    let mut goods = goods;
                    goods.index = daily_index;
                    layout.daily.push(goods);
                    daily_index += 1;
                }
            }
        }
        if layout.daily.is_empty() {
            layout.daily = builtin_daily;
        }
        if layout.featured.is_empty() {
            layout.featured = builtin_featured;
        }
        Ok(layout)
    }

    /// The 1631 daily purchase list is player-specific and resets at the same
    /// local midnight used by `shop_calendar_strings`.
    pub fn today_bought_shop_items(&self, player: i64, now: i64) -> Result<Vec<u32>, ClientError> {
        let day_start = (now + 8 * 3_600).div_euclid(86_400) * 86_400 - 8 * 3_600;
        let mut statement = self.connection.prepare(
            "SELECT item_id FROM client_shop_purchases
              WHERE player_id = ?1 AND purchased_at >= ?2 AND purchased_at < ?3",
        )?;
        let purchased: Vec<i64> = statement
            .query_map(params![player, day_start, day_start + 86_400], |row| {
                row.get(0)
            })?
            .collect::<Result<_, _>>()?;
        let layout = self.shop_layout(now)?;
        let displayed = layout
            .daily
            .iter()
            .chain(&layout.featured)
            .chain(&layout.limited);
        let displayed: Vec<&[u32]> = displayed.map(|row| row.type_ids.as_slice()).collect();
        let (selection, _, _) = crate::players::original_shop_for_time(now);
        let mut type_ids = Vec::new();
        for entry in self.load_shop_entries(true)? {
            if purchased.contains(&entry.id)
                && shop_entry_in_rotation(&entry, selection)
                && displayed.contains(&entry.type_ids.as_slice())
            {
                type_ids.extend(entry.type_ids);
            }
        }
        for entry in builtin_shop_entries(now) {
            if purchased.contains(&entry.id) && displayed.contains(&entry.type_ids.as_slice()) {
                type_ids.extend(entry.type_ids);
            }
        }
        type_ids.sort_unstable();
        type_ids.dedup();
        Ok(type_ids)
    }

    /// Charge, decrement stock and grant every requested product in one
    /// transaction. Every admin row is re-read here, so a stale list, a
    /// disabled product or a failed grant rolls the whole request back.
    pub fn purchase_shop_items(
        &self,
        player: i64,
        requested_type_ids: &[u32],
        catalog: &Catalog,
    ) -> Result<Vec<u32>, (u32, ClientError)> {
        self.purchase_shop_items_with_grants(player, requested_type_ids, catalog, None)
            .map(|purchase| purchase.requested_type_ids)
    }

    /// `shop_type` is the client's selected 5021 group; 5023 has no group.
    pub fn purchase_shop_items_with_grants(
        &self,
        player: i64,
        requested_type_ids: &[u32],
        catalog: &Catalog,
        shop_type: Option<u8>,
    ) -> Result<ShopPurchase, (u32, ClientError)> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| (0, ClientError::Store(StoreError::Invalid("system clock"))))?
            .as_secs()
            .min(i64::MAX as u64) as i64;
        self.purchase_shop_items_with_grants_at(player, requested_type_ids, catalog, shop_type, now)
    }

    /// Timestamp-explicit purchase path used by tests and by callers that
    /// already resolved the native shop calendar.
    pub fn purchase_shop_items_at(
        &self,
        player: i64,
        requested_type_ids: &[u32],
        catalog: &Catalog,
        now: i64,
    ) -> Result<Vec<u32>, (u32, ClientError)> {
        self.purchase_shop_items_with_grants_at(player, requested_type_ids, catalog, None, now)
            .map(|purchase| purchase.requested_type_ids)
    }

    pub fn purchase_shop_items_with_grants_at(
        &self,
        player: i64,
        requested_type_ids: &[u32],
        catalog: &Catalog,
        shop_type: Option<u8>,
        now: i64,
    ) -> Result<ShopPurchase, (u32, ClientError)> {
        let failure_type_id = requested_type_ids.first().copied().unwrap_or(0);
        let transaction =
            Transaction::new_unchecked(&self.connection, rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| (failure_type_id, ClientError::Storage(error)))?;
        let entries = self
            .load_shop_entries(false)
            .map_err(|error| (failure_type_id, error))?;
        let layout = self
            .shop_layout(now)
            .map_err(|error| (failure_type_id, error))?;
        let (selection, _, _) = crate::players::original_shop_for_time(now);
        let builtin = builtin_shop_entries(now);
        let mut bought = Vec::with_capacity(requested_type_ids.len());
        let mut granted = Vec::new();
        let mut bought_entries = Vec::with_capacity(requested_type_ids.len());
        for requested_type_id in requested_type_ids {
            if bought.contains(requested_type_id) {
                return Err((*requested_type_id, ClientError::DuplicateItem));
            }
            let matches = |entry: &&ShopEntry| {
                entry.enabled
                    && shop_group_matches(&entry.item_type, shop_type)
                    && shop_entry_in_rotation(entry, selection)
                    && entry.type_ids.contains(requested_type_id)
            };
            let admin_entry = entries
                .iter()
                .filter(matches)
                .find(|entry| bought_entries.contains(&entry.id))
                .or_else(|| entries.iter().find(matches));
            if let Some(entry) = admin_entry {
                if bought_entries.contains(&entry.id) {
                    bought.push(*requested_type_id);
                    continue;
                }
                if entry.unique
                    && purchase_already_exists(&transaction, player, entry.id)
                        .map_err(|error| (*requested_type_id, error))?
                {
                    return Err((*requested_type_id, ClientError::DuplicateItem));
                }
                let (enabled, price, currency, stock, payload): (
                    bool,
                    i64,
                    String,
                    Option<i64>,
                    String,
                ) = transaction
                    .query_row(
                        "SELECT enabled, price, currency, stock, payload
                           FROM admin_shop_items WHERE id = ?1",
                        params![entry.id],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)? != 0,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(|error| (*requested_type_id, ClientError::Storage(error)))?
                    .ok_or((*requested_type_id, ClientError::UnknownItem))?;
                if !enabled {
                    return Err((*requested_type_id, ClientError::Disabled));
                }
                if price < 0 || price > i32::MAX as i64 || stock.is_some_and(|stock| stock < 0) {
                    return Err((
                        *requested_type_id,
                        ClientError::Store(StoreError::Invalid("shop row")),
                    ));
                }
                let payload: Value = serde_json::from_str(&payload).map_err(|_| {
                    (
                        *requested_type_id,
                        ClientError::Store(StoreError::Invalid("shop payload JSON")),
                    )
                })?;
                let payload = admin_store::normalize_shop_payload(&payload)
                    .map_err(|error| (*requested_type_id, ClientError::Store(error)))?;
                if !payload.type_ids.contains(requested_type_id) {
                    return Err((*requested_type_id, ClientError::UnknownItem));
                }
                let currency = admin_store::canonical_shop_currency(&currency).ok_or((
                    *requested_type_id,
                    ClientError::Store(StoreError::Invalid("shop currency")),
                ))?;
                let sold: i64 = transaction
                    .query_row(
                        "SELECT sold FROM client_shop_sold WHERE item_id = ?1",
                        params![entry.id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|error| (*requested_type_id, ClientError::Storage(error)))?
                    .unwrap_or(0);
                if stock.is_some_and(|stock| sold >= stock) {
                    return Err((*requested_type_id, ClientError::OutOfStock));
                }
                debit_currency(&transaction, player, currency, price as u64)
                    .map_err(|error| (*requested_type_id, error))?;
                transaction
                    .execute(
                        "INSERT INTO client_shop_sold (item_id, sold) VALUES (?1, 1)
                         ON CONFLICT (item_id) DO UPDATE SET sold = sold + 1",
                        params![entry.id],
                    )
                    .map_err(|error| (*requested_type_id, ClientError::Storage(error)))?;
                if entry.unique {
                    record_shop_purchase(&transaction, player, entry.id, now)
                        .map_err(|error| (*requested_type_id, error))?;
                }
                granted.extend(grant_shop_payload(
                    &transaction,
                    player,
                    *requested_type_id,
                    &payload,
                    catalog,
                )?);
                bought.push(*requested_type_id);
                bought_entries.push(entry.id);
                continue;
            }

            let entry = builtin.iter().find(|entry| {
                let displayed = match entry.shop_type {
                    1 => &layout.featured,
                    2 => &layout.daily,
                    _ => unreachable!(),
                };
                shop_type.is_none_or(|kind| kind == entry.shop_type)
                    && entry.type_ids.contains(requested_type_id)
                    && displayed.iter().any(|row| row.type_ids == entry.type_ids)
            });
            let Some(entry) = entry else {
                let disabled = entries.iter().any(|entry| {
                    !entry.enabled
                        && shop_group_matches(&entry.item_type, shop_type)
                        && shop_entry_in_rotation(entry, selection)
                        && entry.type_ids.contains(requested_type_id)
                });
                return Err((
                    *requested_type_id,
                    if disabled {
                        ClientError::Disabled
                    } else {
                        ClientError::UnknownItem
                    },
                ));
            };
            if bought_entries.contains(&entry.id) {
                bought.push(*requested_type_id);
                continue;
            }
            if purchase_already_exists(&transaction, player, entry.id)
                .map_err(|error| (*requested_type_id, error))?
            {
                return Err((*requested_type_id, ClientError::DuplicateItem));
            }
            debit_currency(
                &transaction,
                player,
                entry.price.currency,
                entry.price.price,
            )
            .map_err(|error| (*requested_type_id, error))?;
            transaction
                .execute(
                    "INSERT INTO client_shop_sold (item_id, sold) VALUES (?1, 1)
                     ON CONFLICT (item_id) DO UPDATE SET sold = sold + 1",
                    params![entry.id],
                )
                .map_err(|error| (*requested_type_id, ClientError::Storage(error)))?;
            record_shop_purchase(&transaction, player, entry.id, now)
                .map_err(|error| (*requested_type_id, error))?;
            for type_id in &entry.type_ids {
                let item = catalog
                    .items()
                    .iter()
                    .copied()
                    .find(|item| item.type_id == *type_id)
                    .ok_or((*requested_type_id, ClientError::UnknownItem))?;
                if grant_catalog_item(&transaction, player, item)
                    .map_err(|error| (*requested_type_id, error))?
                {
                    granted.push(*type_id);
                }
            }
            bought.push(*requested_type_id);
            bought_entries.push(entry.id);
        }
        transaction
            .commit()
            .map_err(|error| (failure_type_id, ClientError::Storage(error)))?;
        Ok(ShopPurchase {
            requested_type_ids: bought,
            granted_type_ids: granted,
        })
    }

    // --------------------------------------------------------- activity ----

    pub fn activities(&self, player: i64) -> Result<Vec<ActivityView>, ClientError> {
        if !self.table_exists("admin_activities")? {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT a.id, a.name, a.description, a.conditions, a.rewards,
                    a.starts_at, a.ends_at,
                    COALESCE(p.progress, 0), COALESCE(p.claimed, 0)
               FROM admin_activities a
               LEFT JOIN client_activity_progress p
                    ON p.activity_id = a.id AND p.player_id = ?1
              WHERE a.enabled = 1 ORDER BY a.id",
        )?;
        let rows = statement.query_map(params![player], |row| {
            let conditions: String = row.get(3)?;
            let rewards: String = row.get(4)?;
            Ok(ActivityView {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                event: String::new(),
                target: 0,
                mode: None,
                client_acti_id: None,
                rewards: serde_json::from_str(&rewards).unwrap_or(Value::Null),
                starts_at: row.get(5)?,
                ends_at: row.get(6)?,
                progress: row.get::<_, i64>(7)? as u64,
                claimed: row.get::<_, i64>(8)? != 0,
            })
            .map(|mut view| {
                let conditions: Value = serde_json::from_str(&conditions).unwrap_or(Value::Null);
                apply_conditions(&mut view, &conditions);
                view
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn activity(&self, player: i64, id: i64) -> Result<Option<ActivityView>, ClientError> {
        Ok(self
            .activities(player)?
            .into_iter()
            .find(|activity| activity.id == id))
    }

    /// Apply one real gameplay event to every matching enabled activity.
    pub fn record_event(
        &self,
        player: i64,
        event: &str,
        amount: u64,
        mode: Option<u16>,
        now: i64,
    ) -> Result<Vec<ActivityView>, ClientError> {
        let mut touched = Vec::new();
        for mut activity in self.activities(player)? {
            if activity.event != event || !activity.open(now) || activity.claimed {
                continue;
            }
            if let Some(required) = activity.mode
                && mode != Some(required)
            {
                continue;
            }
            let progress = activity
                .progress
                .saturating_add(amount)
                .min(activity.target.max(1));
            self.connection.execute(
                "INSERT INTO client_activity_progress
                     (player_id, activity_id, progress, claimed, updated_at)
                 VALUES (?1, ?2, ?3, 0, ?4)
                 ON CONFLICT (player_id, activity_id)
                 DO UPDATE SET progress = excluded.progress, updated_at = excluded.updated_at
                  WHERE client_activity_progress.claimed = 0",
                params![player, activity.id, progress as i64, now],
            )?;
            activity.progress = progress;
            touched.push(activity);
        }
        Ok(touched)
    }

    /// Persist the reward and claimed marker in the same SQLite transaction.
    pub fn claim(
        &self,
        player: i64,
        id: i64,
        now: i64,
        catalog: &crate::catalog::Catalog,
    ) -> Result<(ActivityView, Rewards), ClientError> {
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let activity = self.activity(player, id)?.ok_or(ClientError::NotFound)?;
        if activity.claimed {
            return Err(ClientError::AlreadyClaimed);
        }
        if !activity.complete() || !activity.open(now) {
            return Err(ClientError::NotEligible);
        }
        let conditions: String = transaction.query_row(
            "SELECT conditions FROM admin_activities WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        let conditions: Value = serde_json::from_str(&conditions)
            .map_err(|_| ClientError::Store(StoreError::Invalid("activity conditions")))?;
        validate_activity_conditions(&conditions)
            .map_err(|error| ClientError::Store(StoreError::Invalid(error)))?;
        let rewards = validate_activity_rewards(&activity.rewards, Some(catalog))
            .map_err(|error| ClientError::Store(StoreError::Invalid(error)))?;
        for type_id in rewards.items.keys() {
            let item = catalog
                .items()
                .iter()
                .copied()
                .find(|item| item.type_id == *type_id)
                .ok_or(ClientError::UnknownItem)?;
            grant_catalog_item(&transaction, player, item)?;
        }
        for (currency, amount) in [
            ("star_coins", rewards.star_coins),
            ("raw_stones", rewards.raw_stones),
        ] {
            if amount == 0 {
                continue;
            }
            credit_currency(&transaction, player, currency, amount)?;
        }
        let changed = transaction.execute(
            "UPDATE client_activity_progress SET claimed = 1, updated_at = ?3
              WHERE player_id = ?1 AND activity_id = ?2 AND claimed = 0 AND progress >= ?4",
            params![player, id, now, activity.target as i64],
        )?;
        if changed == 0 {
            return Err(ClientError::AlreadyClaimed);
        }
        transaction.commit()?;
        let mut activity = activity;
        activity.claimed = true;
        Ok((activity, rewards))
    }

    // ---------------------------------------------------------- notices ----

    pub fn published_notices(&self) -> Result<Vec<NoticeView>, ClientError> {
        if !self.table_exists("admin_notices")? {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT id, title, body_markdown, kind, rewards,
                    COALESCE(published_at, updated_at)
               FROM admin_notices WHERE status = 'published' ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            let rewards: String = row.get(4)?;
            Ok(NoticeView {
                id: row.get(0)?,
                title: row.get(1)?,
                body: row.get(2)?,
                kind: row.get(3)?,
                rewards: serde_json::from_str(&rewards).unwrap_or(Value::Null),
                published_at: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Create one mailbox row per published notice for this player. The unique
    /// `(player_id, notice_id)` index makes repeated logins idempotent.
    pub fn ensure_mails(&self, player: i64, now: i64) -> Result<(), ClientError> {
        for notice in self.published_notices()? {
            let rewards = parse_rewards(&notice.rewards);
            // A marquee without an attachment is only the lobby bulletin; it
            // would otherwise add an empty mailbox row on every publish.
            if notice.kind == "marquee" && rewards.is_empty() {
                continue;
            }
            // The mail panel renders `content` through a rich-mode TextInfo
            // (`mail_panel.nxs` `Panel.loaded` → `_content.enable_rich_mode`),
            // so the native markup replaces the old plain downgrade.
            let rich = crate::announcement_rich::markdown_to_mail_body(&notice.body);
            let mut dat = json!({
                "subject": notice.title,
                "content": rich.markup,
                "content_plain": rich.plain,
                "reward_id": notice.id,
            });
            if !rich.notes.is_empty() {
                dat["content_notes"] = json!(rich.notes);
            }
            if rewards.star_coins > 0 {
                dat["cash"] = json!(rewards.star_coins);
            }
            if rewards.raw_stones > 0 {
                dat["gem"] = json!(rewards.raw_stones);
            }
            if !rewards.items.is_empty() {
                let items: BTreeMap<String, u32> = rewards
                    .items
                    .iter()
                    .map(|(type_id, amount)| (type_id.to_string(), *amount))
                    .collect();
                dat["items"] = json!(items);
            }
            self.connection.execute(
                "INSERT OR IGNORE INTO client_mail
                     (player_id, notice_id, mail_type, send_ts, is_read, is_extracted, js_dat)
                 VALUES (?1, ?2, 0, ?3, 0, 0, ?4)",
                params![
                    player,
                    notice.id,
                    now.clamp(0, i64::from(u32::MAX)),
                    dat.to_string()
                ],
            )?;
        }
        Ok(())
    }

    pub fn mails(&self, player: i64) -> Result<Vec<MailRow>, ClientError> {
        let mut statement = self.connection.prepare(
            "SELECT mail_id, mail_type, send_ts, is_read, is_extracted, js_dat
               FROM client_mail WHERE player_id = ?1 ORDER BY mail_id",
        )?;
        let rows = statement.query_map(params![player], |row| {
            Ok(MailRow {
                mail_id: row.get::<_, i64>(0)? as u32,
                mail_type: row.get::<_, i64>(1)? as u32,
                send_ts: row.get::<_, i64>(2)? as u32,
                is_read: row.get::<_, i64>(3)? != 0,
                is_extracted: row.get::<_, i64>(4)? != 0,
                js_dat: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn mail(&self, player: i64, mail_id: u32) -> Result<Option<MailRow>, ClientError> {
        Ok(self
            .mails(player)?
            .into_iter()
            .find(|mail| mail.mail_id == mail_id))
    }

    pub fn mark_mail_read(&self, player: i64, mail_id: u32) -> Result<bool, ClientError> {
        let changed = self.connection.execute(
            "UPDATE client_mail SET is_read = 1 WHERE player_id = ?1 AND mail_id = ?2",
            params![player, i64::from(mail_id)],
        )?;
        Ok(changed > 0)
    }

    /// Claim a mailbox attachment. The extracted flag flips first, so a second
    /// request can never hand the same reward out again.
    pub fn begin_extract(&self, player: i64, mail_id: u32) -> Result<MailExtract, ClientError> {
        let mail = self.mail(player, mail_id)?.ok_or(ClientError::NotFound)?;
        let changed = self.connection.execute(
            "UPDATE client_mail SET is_extracted = 1, is_read = 1
              WHERE player_id = ?1 AND mail_id = ?2 AND is_extracted = 0",
            params![player, i64::from(mail_id)],
        )?;
        if changed == 0 {
            return Err(ClientError::AlreadyClaimed);
        }
        let dat: Value = serde_json::from_str(&mail.js_dat).unwrap_or(Value::Null);
        Ok(MailExtract {
            mail_id,
            rewards: parse_rewards(&dat),
        })
    }

    pub fn delete_mail(&self, player: i64, mail_id: u32) -> Result<bool, ClientError> {
        let changed = self.connection.execute(
            "DELETE FROM client_mail WHERE player_id = ?1 AND mail_id = ?2 AND is_extracted = 1",
            params![player, i64::from(mail_id)],
        )?;
        Ok(changed > 0)
    }

    // ---------------------------------------------------------- reports ----

    pub fn report_player_exists(&self, player_id: i64) -> Result<bool, ClientError> {
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM players WHERE id = ?1",
                params![player_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_report(
        &self,
        player_id: i64,
        reporter_player_id: i64,
        category: &str,
        content: &str,
        evidence: &Value,
        now: i64,
    ) -> Result<i64, ClientError> {
        let report = admin_store::create_report(
            &self.connection,
            player_id,
            Some(reporter_player_id),
            category,
            content,
            evidence,
            now,
        )?;
        Ok(report.id)
    }

    pub fn attach_screenshot(
        &self,
        report_id: i64,
        reporter: i64,
        url: &str,
        now: i64,
    ) -> Result<bool, ClientError> {
        let row: Option<(String, Option<i64>)> = self
            .connection
            .query_row(
                "SELECT evidence, reporter_player_id FROM admin_reports WHERE id = ?1",
                params![report_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((evidence, reporter_player_id)) = row else {
            return Ok(false);
        };
        if reporter_player_id != Some(reporter) {
            return Ok(false);
        }
        let mut value: Value = serde_json::from_str(&evidence).unwrap_or(Value::Null);
        if !value.is_object() {
            value = json!({});
        }
        value["screenshot"] = json!(url);
        self.connection.execute(
            "UPDATE admin_reports SET evidence = ?2, updated_at = ?3 WHERE id = ?1",
            params![report_id, value.to_string(), now],
        )?;
        Ok(true)
    }

    // ---------------------------------------------------------- invites ----

    #[allow(clippy::too_many_arguments)]
    pub fn create_invite(
        &self,
        inviter: u64,
        inviter_name: &str,
        target: u64,
        room_id: u64,
        seat: u64,
        match_type: u64,
        now: i64,
    ) -> Result<u64, ClientError> {
        self.connection.execute(
            "INSERT INTO client_room_invites
                 (kind, inviter_id, inviter_name, target_id, room_id, seat, match_type,
                  created_at, status)
             VALUES ('room', ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending')",
            params![
                inviter as i64,
                inviter_name,
                target as i64,
                room_id as i64,
                seat as i64,
                match_type as i64,
                now
            ],
        )?;
        Ok(self.connection.last_insert_rowid() as u64)
    }

    pub fn record_chat_invite(
        &self,
        inviter: u64,
        inviter_name: &str,
        room_id: u64,
        match_type: u64,
        now: i64,
    ) -> Result<u64, ClientError> {
        self.connection.execute(
            "INSERT INTO client_room_invites
                 (kind, inviter_id, inviter_name, target_id, room_id, seat, match_type,
                  created_at, status)
             VALUES ('chat', ?1, ?2, 0, ?3, 0, ?4, ?5, 'posted')",
            params![
                inviter as i64,
                inviter_name,
                room_id as i64,
                match_type as i64,
                now
            ],
        )?;
        Ok(self.connection.last_insert_rowid() as u64)
    }

    pub fn pending_invite(
        &self,
        session: u64,
        target: u64,
        now: i64,
    ) -> Result<Option<InviteRow>, ClientError> {
        let row = self
            .connection
            .query_row(
                "SELECT invite_session_id, inviter_id, inviter_name, target_id, room_id, seat,
                        match_type, created_at, status
                   FROM client_room_invites
                  WHERE invite_session_id = ?1 AND target_id = ?2 AND status = 'pending'",
                params![session as i64, target as i64],
                invite_from_row,
            )
            .optional()?;
        Ok(row.filter(|row| now.saturating_sub(row.created_at) <= INVITE_TTL_SECONDS))
    }

    pub fn set_invite_status(
        &self,
        session: u64,
        status: &str,
        now: i64,
    ) -> Result<(), ClientError> {
        self.connection.execute(
            "UPDATE client_room_invites SET status = ?2, responded_at = ?3
              WHERE invite_session_id = ?1",
            params![session as i64, status, now],
        )?;
        Ok(())
    }

    /// Recent invites for the admin live snapshot (`invites` array).
    pub fn recent_invites(&self, limit: usize) -> Result<Vec<Value>, ClientError> {
        let mut statement = self.connection.prepare(
            "SELECT invite_session_id, inviter_id, inviter_name, target_id, room_id, seat,
                    match_type, created_at, status
               FROM client_room_invites ORDER BY invite_session_id DESC LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], invite_from_row)?;
        let mut invites = Vec::new();
        for row in rows {
            let row = row?;
            invites.push(json!({
                "id": row.session_id,
                "kind": "invite",
                "channel": "room",
                "sender_guid": row.inviter,
                "sender_name": row.inviter_name,
                "target_guid": row.target,
                "room_id": row.room_id,
                "room_code": row.room_id,
                "mode": row.match_type,
                "status": row.status,
                "created_at": row.created_at,
                "invite": {
                    "room_id": row.room_id,
                    "room_code": row.room_id,
                    "mode": row.match_type,
                },
            }));
        }
        Ok(invites)
    }
}

fn invite_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InviteRow> {
    Ok(InviteRow {
        session_id: row.get::<_, i64>(0)? as u64,
        inviter: row.get::<_, i64>(1)? as u64,
        inviter_name: row.get(2)?,
        target: row.get::<_, i64>(3)? as u64,
        room_id: row.get::<_, i64>(4)? as u64,
        seat: row.get::<_, i64>(5)? as u64,
        match_type: row.get::<_, i64>(6)? as u64,
        created_at: row.get(7)?,
        status: row.get(8)?,
    })
}

fn apply_conditions(view: &mut ActivityView, conditions: &Value) {
    let Some(object) = conditions.as_object() else {
        return;
    };
    view.event = text(object.get("event").or_else(|| object.get("type")));
    view.target = number(object.get("target").or_else(|| object.get("max")));
    view.mode = object
        .get("mode")
        .and_then(Value::as_u64)
        .and_then(|mode| u16::try_from(mode).ok());
    view.client_acti_id = object
        .get("client_acti_id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok());
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn number(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::String(text)) => text.parse().unwrap_or(0),
        _ => 0,
    }
}

fn grant_shop_payload(
    transaction: &Transaction<'_>,
    player: i64,
    requested_type_id: u32,
    payload: &admin_store::NormalizedShopPayload,
    catalog: &Catalog,
) -> Result<Vec<u32>, (u32, ClientError)> {
    if let (Some(grant_currency), Some(amount)) = (payload.grant_currency, payload.grant_amount) {
        credit_currency(transaction, player, grant_currency, amount)
            .map_err(|error| (requested_type_id, error))?;
        return Ok(Vec::new());
    }
    let mut granted = Vec::new();
    for type_id in &payload.type_ids {
        let item = catalog
            .items()
            .iter()
            .copied()
            .find(|item| item.type_id == *type_id)
            .ok_or((requested_type_id, ClientError::UnknownItem))?;
        if grant_catalog_item(transaction, player, item)
            .map_err(|error| (requested_type_id, error))?
        {
            granted.push(*type_id);
        }
    }
    Ok(granted)
}

fn purchase_already_exists(
    transaction: &Transaction<'_>,
    player: i64,
    item_id: i64,
) -> Result<bool, ClientError> {
    Ok(transaction
        .query_row(
            "SELECT 1 FROM client_shop_purchases WHERE player_id = ?1 AND item_id = ?2",
            params![player, item_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some())
}

fn record_shop_purchase(
    transaction: &Transaction<'_>,
    player: i64,
    item_id: i64,
    now: i64,
) -> Result<(), ClientError> {
    transaction.execute(
        "INSERT INTO client_shop_purchases (player_id, item_id, purchased_at)
         VALUES (?1, ?2, ?3)",
        params![player, item_id, now],
    )?;
    Ok(())
}

fn grant_catalog_item(
    transaction: &Transaction<'_>,
    player: i64,
    item: CatalogItem,
) -> Result<bool, ClientError> {
    let inserted = transaction.execute(
        "INSERT OR IGNORE INTO player_owned_items (player_id, kind, type_id)
         VALUES (?1, ?2, ?3)",
        params![player, item.kind.as_str(), item.type_id],
    )?;
    Ok(inserted != 0)
}

fn credit_currency(
    transaction: &Transaction<'_>,
    player: i64,
    currency: &str,
    amount: u64,
) -> Result<(), ClientError> {
    if amount == 0 {
        return Ok(());
    }
    let (balance, unlimited): (i64, bool) = transaction
        .query_row(
            "SELECT balance, unlimited FROM player_currency_accounts
              WHERE player_id = ?1 AND currency = ?2",
            params![player, currency],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, false));
    let balance = i64::try_from(amount)
        .ok()
        .and_then(|amount| balance.checked_add(amount))
        .filter(|balance| unlimited || *balance <= i32::MAX as i64)
        .ok_or(ClientError::Store(StoreError::Invalid(
            "currency reward balance",
        )))?;
    transaction.execute(
        "INSERT INTO player_currency_accounts (player_id, currency, balance, unlimited)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (player_id, currency) DO UPDATE SET balance = excluded.balance",
        params![player, currency, balance, unlimited],
    )?;
    Ok(())
}

fn debit_currency(
    transaction: &Transaction<'_>,
    player: i64,
    currency: &str,
    amount: u64,
) -> Result<(), ClientError> {
    let amount =
        i64::try_from(amount).map_err(|_| ClientError::Store(StoreError::Invalid("shop price")))?;
    transaction.execute(
        "INSERT OR IGNORE INTO player_currency_accounts
             (player_id, currency, balance, unlimited)
         VALUES (?1, ?2, 0, 0)",
        params![player, currency],
    )?;
    let changed = transaction.execute(
        "UPDATE player_currency_accounts
            SET balance = CASE WHEN unlimited THEN balance ELSE balance - ?3 END
          WHERE player_id = ?1 AND currency = ?2 AND (unlimited OR balance >= ?3)",
        params![player, currency, amount],
    )?;
    if changed == 0 {
        return Err(ClientError::InsufficientFunds);
    }
    Ok(())
}

/// Accept the reward shapes the panel can produce. Unknown keys are ignored
/// rather than guessed at.
pub fn parse_rewards(value: &Value) -> Rewards {
    let mut rewards = Rewards::default();
    match value {
        Value::Object(object) => {
            rewards.star_coins = number(object.get("star_coins").or_else(|| object.get("cash")));
            rewards.raw_stones = number(object.get("raw_stones").or_else(|| object.get("gem")));
            if let Some(items) = object.get("items") {
                match items {
                    Value::Object(map) => {
                        for (key, amount) in map {
                            if let (Ok(type_id), Some(amount)) =
                                (key.parse::<u32>(), amount.as_u64())
                                && amount > 0
                            {
                                *rewards.items.entry(type_id).or_default() +=
                                    u32::try_from(amount).unwrap_or(u32::MAX);
                            }
                        }
                    }
                    Value::Array(list) => {
                        for item in list {
                            let type_id = item
                                .get("type_id")
                                .and_then(Value::as_u64)
                                .and_then(|id| u32::try_from(id).ok());
                            let amount = item.get("amount").and_then(Value::as_u64).unwrap_or(1);
                            if let Some(type_id) = type_id
                                && amount > 0
                            {
                                *rewards.items.entry(type_id).or_default() +=
                                    u32::try_from(amount).unwrap_or(u32::MAX);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Value::Array(list) => {
            for item in list {
                if let Some(currency) = item.get("currency").and_then(Value::as_str) {
                    let amount = item.get("amount").and_then(Value::as_u64).unwrap_or(0);
                    match currency {
                        "star_coins" | "cash" => rewards.star_coins += amount,
                        "raw_stones" | "gem" => rewards.raw_stones += amount,
                        _ => {}
                    }
                }
                if let (Some(type_id), Some(amount)) = (
                    item.get("type_id")
                        .and_then(Value::as_u64)
                        .and_then(|id| u32::try_from(id).ok()),
                    item.get("amount").and_then(Value::as_u64),
                ) && amount > 0
                {
                    *rewards.items.entry(type_id).or_default() +=
                        u32::try_from(amount).unwrap_or(u32::MAX);
                }
            }
        }
        _ => {}
    }
    rewards
}

/// Activity configurations must describe events and rewards the runtime can execute.
pub(crate) fn validate_activity_conditions(value: &Value) -> Result<(), &'static str> {
    let object = value.as_object().ok_or("activity conditions")?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "event" | "type" | "target" | "max" | "mode" | "client_acti_id"
        )
    }) || (object.contains_key("event") && object.contains_key("type"))
        || (object.contains_key("target") && object.contains_key("max"))
    {
        return Err("activity conditions");
    }
    let event = object
        .get("event")
        .or_else(|| object.get("type"))
        .and_then(Value::as_str)
        .filter(|event| matches!(*event, "online_seconds" | "kill" | "match_complete"))
        .ok_or("activity event")?;
    object
        .get("target")
        .or_else(|| object.get("max"))
        .and_then(Value::as_u64)
        .filter(|target| *target > 0 && *target <= i32::MAX as u64)
        .ok_or("activity target")?;
    if let Some(mode) = object.get("mode") {
        let mode = mode
            .as_u64()
            .and_then(|mode| u16::try_from(mode).ok())
            .filter(|mode| {
                matches!(*mode, 700..=704)
                    || crate::identity::modes::registry::state_machine(*mode).is_some()
            })
            .ok_or("activity mode")?;
        if event == "online_seconds" || mode == 0 {
            return Err("activity mode");
        }
    }
    if let Some(id) = object.get("client_acti_id") {
        id.as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .filter(|id| *id > 0)
            .ok_or("client activity id")?;
    }
    Ok(())
}

fn activity_reward_item(
    rewards: &mut Rewards,
    id: u32,
    amount: u64,
    catalog: Option<&crate::catalog::Catalog>,
) -> Result<(), &'static str> {
    if id == 0
        || amount != 1
        || rewards.items.contains_key(&id)
        || catalog.is_some_and(|catalog| !catalog.items().iter().any(|item| item.type_id == id))
    {
        return Err("activity reward item");
    }
    rewards.items.insert(id, 1);
    Ok(())
}

fn activity_reward_entry(
    rewards: &mut Rewards,
    value: &Value,
    catalog: Option<&crate::catalog::Catalog>,
) -> Result<(), &'static str> {
    let object = value.as_object().ok_or("activity rewards")?;
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "currency" | "type_id" | "amount"))
    {
        return Err("activity rewards");
    }
    let amount = object
        .get("amount")
        .and_then(Value::as_u64)
        .ok_or("activity reward amount")?;
    if let Some(currency) = object.get("currency") {
        let currency = currency.as_str().ok_or("activity reward currency")?;
        if object.contains_key("type_id") || amount == 0 {
            return Err("activity rewards");
        }
        let balance = match currency {
            "star_coins" | "cash" => &mut rewards.star_coins,
            "raw_stones" | "gem" => &mut rewards.raw_stones,
            _ => return Err("activity reward currency"),
        };
        *balance = balance
            .checked_add(amount)
            .filter(|amount| *amount <= i32::MAX as u64)
            .ok_or("activity reward amount")?;
        return Ok(());
    }
    let id = object
        .get("type_id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
        .ok_or("activity reward item")?;
    activity_reward_item(rewards, id, amount, catalog)
}

pub(crate) fn validate_activity_rewards(
    value: &Value,
    catalog: Option<&crate::catalog::Catalog>,
) -> Result<Rewards, &'static str> {
    let mut rewards = Rewards::default();
    match value {
        Value::Object(object) => {
            if object.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "star_coins" | "cash" | "raw_stones" | "gem" | "items"
                )
            }) || (object.contains_key("star_coins") && object.contains_key("cash"))
                || (object.contains_key("raw_stones") && object.contains_key("gem"))
            {
                return Err("activity rewards");
            }
            for (keys, target) in [
                (["star_coins", "cash"], &mut rewards.star_coins),
                (["raw_stones", "gem"], &mut rewards.raw_stones),
            ] {
                if let Some(value) = object.get(keys[0]).or_else(|| object.get(keys[1])) {
                    *target = value
                        .as_u64()
                        .filter(|amount| *amount <= i32::MAX as u64)
                        .ok_or("activity reward amount")?;
                }
            }
            if let Some(items) = object.get("items") {
                match items {
                    Value::Object(items) => {
                        for (id, amount) in items {
                            let id = id.parse::<u32>().map_err(|_| "activity reward item")?;
                            activity_reward_item(
                                &mut rewards,
                                id,
                                amount.as_u64().ok_or("activity reward amount")?,
                                catalog,
                            )?;
                        }
                    }
                    Value::Array(items) => {
                        for item in items {
                            let mut item = item.clone();
                            if let Some(object) = item.as_object_mut() {
                                object.entry("amount").or_insert(json!(1));
                            }
                            activity_reward_entry(&mut rewards, &item, catalog)?;
                        }
                    }
                    _ => return Err("activity rewards"),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                activity_reward_entry(&mut rewards, item, catalog)?;
            }
        }
        _ => return Err("activity rewards"),
    }
    if rewards.is_empty() {
        return Err("activity rewards");
    }
    Ok(rewards)
}

/// Minimal Markdown downgrade for the native mail body. The client renders
/// `#r` newlines and colour tags only, so links keep their text and URL.
pub fn markdown_to_plain(markdown: &str) -> String {
    let mut text = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(start) = rest.find("](") {
        if let Some(label_start) = rest[..start].rfind('[') {
            text.push_str(&rest[..label_start]);
            let label = &rest[label_start + 1..start];
            let Some(end) = rest[start + 2..].find(')') else {
                rest = &rest[start + 2..];
                continue;
            };
            let url = &rest[start + 2..start + 2 + end];
            if label == url {
                text.push_str(label);
            } else {
                text.push_str(label);
                text.push_str(" (");
                text.push_str(url);
                text.push(')');
            }
            rest = &rest[start + 2 + end + 1..];
            continue;
        }
        text.push_str(&rest[..start + 2]);
        rest = &rest[start + 2..];
    }
    text.push_str(rest);
    let mut plain = String::with_capacity(text.len());
    for line in text.lines() {
        let line = line.trim_start();
        let line = line.strip_prefix("# ").unwrap_or(line);
        let line = line.strip_prefix("## ").unwrap_or(line);
        let line = line.strip_prefix("### ").unwrap_or(line);
        plain.push_str(line.trim_end());
        plain.push_str("#r");
    }
    plain
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim_end_matches("#r")
        .to_owned()
}

// --------------------------------------------------------------- codecs ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityCommon {
    pub reddot: u8,
    pub open_status: u8,
    pub start_time: u64,
    pub end_time: u64,
    pub open_type: u8,
    pub daily_valid_status: u8,
}

pub fn encode_activity_data(
    acti_id: u32,
    common: ActivityCommon,
    int_dats: &[i32],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_ACTIVITY_DATA);
    out.extend(fields::encode_u32(acti_id));
    out.push(common.reddot);
    out.push(common.open_status);
    out.extend(fields::encode_u64(common.start_time));
    out.extend(fields::encode_u64(common.end_time));
    out.push(common.open_type);
    out.push(common.daily_valid_status);
    count(&mut out, int_dats.len())?;
    for value in int_dats {
        out.extend(fields::encode_i32(*value));
    }
    Ok(out)
}

pub fn encode_activity_op(
    acti_id: u32,
    op_name: &str,
    args: &[u64],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_ACTIVITY_OP_REQUEST);
    out.extend(fields::encode_u32(acti_id));
    string(&mut out, op_name)?;
    count(&mut out, args.len())?;
    for value in args {
        out.extend(fields::encode_u64(*value));
    }
    Ok(out)
}

/// `c_shop_gift_buy_result` (1663): the native gift-shop confirmation.
pub fn encode_shop_gift_buy_result(
    gift_id: u32,
    gift_buy_count: u32,
    gift_buy_time: u32,
    gift_sel_list: &[u32],
    rewards: &[u32],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_SHOP_GIFT_BUY_RESULT);
    out.extend(fields::encode_u32(gift_id));
    out.extend(fields::encode_u32(gift_buy_count));
    out.extend(fields::encode_u32(gift_buy_time));
    count(&mut out, gift_sel_list.len())?;
    for value in gift_sel_list {
        out.extend(fields::encode_u32(*value));
    }
    count(&mut out, rewards.len())?;
    for value in rewards {
        out.extend(fields::encode_u32(*value));
    }
    Ok(out)
}

pub fn encode_formal_mail_list(mails: &[MailRow]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_FORMAL_MAIL_LIST);
    count(&mut out, mails.len())?;
    for mail in mails {
        out.extend(fields::encode_u32(mail.mail_id));
        out.extend(fields::encode_u32(mail.mail_type));
        out.extend(fields::encode_u32(mail.send_ts));
        out.push(u8::from(mail.is_read));
        out.push(u8::from(mail.is_extracted));
        string(&mut out, &mail.js_dat)?;
    }
    Ok(out)
}

pub fn encode_formal_mail_extract(mail_id: u32) -> Vec<u8> {
    let mut out = message(C_FORMAL_MAIL_EXTRACT);
    out.extend(fields::encode_u32(mail_id));
    out
}

pub fn encode_formal_mail_extract_all(ids: &[u32]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_FORMAL_MAIL_EXTRACT_ALL);
    count(&mut out, ids.len())?;
    for id in ids {
        out.extend(fields::encode_u32(*id));
    }
    Ok(out)
}

pub fn encode_formal_mail_del(mail_id: u32) -> Vec<u8> {
    let mut out = message(C_FORMAL_MAIL_DEL);
    out.extend(fields::encode_u32(mail_id));
    out
}

/// `c_buy_result { type_id, count, result }` is the protocol's purchase
/// result frame. The private server uses `result` for its own outcome codes.
pub fn encode_buy_result(type_id: u32, count: u32, result: u8) -> Vec<u8> {
    let mut out = message(C_BUY_RESULT);
    out.extend(fields::encode_u32(type_id));
    out.extend(fields::encode_u32(count));
    out.push(result);
    out
}

/// Game42 displays its string argument through the client's generic message
/// template. Game590 carries the result code but its client handler is empty.
pub fn encode_shop_failure_tip(error: &ClientError) -> Result<Vec<u8>, FieldError> {
    let text = match error {
        ClientError::InsufficientFunds => "余额不足",
        ClientError::OutOfStock => "商品已售罄",
        ClientError::DuplicateItem => "该商品已购买或请求重复",
        ClientError::Disabled => "商品已下架",
        ClientError::UnknownItem => "商品不可用，请刷新商店",
        _ => "购买失败，请稍后重试",
    };
    let mut out = message(42);
    out.extend(fields::encode_u32(998));
    count(&mut out, 1)?;
    string(&mut out, text)?;
    Ok(out)
}

/// `c_add_announce { content_data }`: the native lobby bulletin (跑马灯).
pub fn encode_add_announce(content: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_ADD_ANNOUNCE);
    string(&mut out, content)?;
    Ok(out)
}

pub fn encode_upload_screenshot_report(
    valid: bool,
    file_path: &str,
    report_id: u64,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_UPLOAD_SCREENSHOT_REPORT);
    out.push(u8::from(valid));
    string(&mut out, file_path)?;
    out.extend(fields::encode_u64(report_id));
    Ok(out)
}

pub fn encode_moments_return_my_notice(
    json_data: &str,
    notice_types: &[u8],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(C_MOMENTS_RETURN_MY_NOTICE);
    string(&mut out, json_data)?;
    count(&mut out, notice_types.len())?;
    out.extend_from_slice(notice_types);
    Ok(out)
}

pub fn encode_room_invite_player(
    session: u64,
    inviter: u64,
    room_id: u64,
    seat: u64,
    match_type: u64,
    players: u64,
    capacity: u64,
) -> Vec<u8> {
    let mut out = message(C_ROOM_INVITE_PLAYER);
    for value in [
        session, inviter, room_id, seat, match_type, players, capacity,
    ] {
        out.extend(fields::encode_u64(value));
    }
    out
}

pub fn encode_editor_room_invite_player(
    scene_id: u64,
    session: u64,
    inviter: u64,
    players: u8,
    match_type: u16,
) -> Vec<u8> {
    let mut out = message(C_EDITOR_ROOM_INVITE_PLAYER);
    out.extend(fields::encode_u64(scene_id));
    out.extend(fields::encode_u64(session));
    out.extend(fields::encode_u64(inviter));
    out.push(players);
    out.extend(fields::encode_u16(match_type));
    out
}

pub fn encode_room_invite_refuse(player_guid: u64, reason: u64) -> Vec<u8> {
    let mut out = message(C_ROOM_INVITE_REFUSE);
    out.extend(fields::encode_u64(player_guid));
    out.extend(fields::encode_u64(reason));
    out
}

/// `YYYYMMDD` and the Monday `YYYYMMDD` of that week (Asia/Singapore, no DST).
pub fn shop_calendar_strings(now: i64) -> (String, String) {
    let local = now + 8 * 60 * 60;
    let days = local.div_euclid(86_400);
    let monday = days - (days + 3).rem_euclid(7);
    (civil_date(days), civil_date(monday))
}

fn civil_date(days_since_epoch: i64) -> String {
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
    format!("{year:04}{month:02}{day:02}")
}


