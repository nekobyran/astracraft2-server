//! Original gift-shop purchases backed by the recovered static tables.
//!
//! The client sends `5100 s_activity_op_request` and expects the native
//! `1663 c_shop_gift_buy_result` plus inventory/currency synchronization.
//! Prices, limits and rewards are always taken from the recovered catalog;
//! fields received from the client are identifiers only.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use crate::catalog::{Catalog, CatalogItem, ItemKind};
use crate::economy::Currency;
use crate::players::{PlayerId, PlayerStore, PlayerStoreError};

const BUNDLED_GIFTS_JSON: &str = include_str!("../defaults/gifts.json");
const SINGAPORE_OFFSET_SECONDS: i64 = 8 * 60 * 60;
const RELATIVE_TIME_BASE_DAYS: i64 = 12_422; // 2004-01-05, the client TIME_BASE.
const MAX_GIFT_PURCHASE_COUNT: u32 = 99;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GiftDocument {
    schema_version: u32,
    sources: Vec<String>,
    gifts: Vec<ShopGift>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShopGift {
    id: u32,
    name: String,
    gift_type: u8,
    currency: String,
    currency_type: u8,
    normal_buy_cost: u64,
    discount_buy_cost: Option<u64>,
    discount_start_date: Option<String>,
    discount_end_date: Option<String>,
    limit_buy_type: u8,
    limit_buy_count: u32,
    init_limit_buy_count: Option<u32>,
    limit_buy_add: Option<u32>,
    fixed_rewards: Vec<RewardDefinition>,
    random_rewards: Vec<RandomReward>,
    select_blocks: Vec<SelectBlock>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewardDefinition {
    reward_id: u32,
    star_coins: u64,
    raw_stones: u64,
    coin: u64,
    items: Vec<RewardItem>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RandomReward {
    reward_id: u32,
    star_coins: u64,
    raw_stones: u64,
    coin: u64,
    items: Vec<RewardItem>,
    weight: u32,
}

impl RandomReward {
    fn definition(&self) -> RewardDefinition {
        RewardDefinition {
            reward_id: self.reward_id,
            star_coins: self.star_coins,
            raw_stones: self.raw_stones,
            coin: self.coin,
            items: self.items.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewardItem {
    type_id: u32,
    amount: u32,
    category: u32,
    kind: ItemKind,
    name: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectBlock {
    block_id: u32,
    type_id: u32,
    category: u32,
    kind: ItemKind,
    name: String,
}

#[derive(Clone, Debug, Default)]
/// Recovered, validated gift definitions keyed by original gift id.
pub struct ShopGiftCatalog {
    gifts: BTreeMap<u32, ShopGift>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GiftOperation {
    Normal,
    Random,
    Select,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftShopRequest {
    pub operation: GiftOperation,
    pub gift_id: u32,
    pub count: u32,
    pub buy_type: u8,
    pub select_id: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PurchaseWindow {
    pub storage_key: Option<String>,
    pub client_time: u32,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiftPurchase {
    pub gift_id: u32,
    pub purchased_after: u32,
    pub client_buy_time: u32,
    pub currency: Option<Currency>,
    pub total_price: u64,
    pub selected_ids: Vec<u32>,
    pub reward_ids: Vec<u32>,
    pub items: Vec<(CatalogItem, u32)>,
    pub star_coins: u64,
    pub raw_stones: u64,
}

#[derive(Debug)]
pub enum GiftCatalogError {
    Json(serde_json::Error),
    Invalid(String),
}

impl fmt::Display for GiftCatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(formatter, "gift catalog JSON: {error}"),
            Self::Invalid(message) => write!(formatter, "gift catalog: {message}"),
        }
    }
}

impl std::error::Error for GiftCatalogError {}

#[derive(Debug)]
pub enum GiftShopError {
    UnknownGift,
    WrongOperation,
    InvalidQuantity,
    InvalidBuyType,
    InvalidSelection,
    UnsupportedGiftType,
    UnsupportedCurrency,
    LimitReached,
    InsufficientFunds,
    Random,
    Store(PlayerStoreError),
}

impl fmt::Display for GiftShopError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnknownGift => "unknown gift",
            Self::WrongOperation => "gift operation does not match gift type",
            Self::InvalidQuantity => "invalid gift quantity",
            Self::InvalidBuyType => "invalid gift buy type",
            Self::InvalidSelection => "invalid gift selection",
            Self::UnsupportedGiftType => "unsupported original gift type",
            Self::UnsupportedCurrency => "gift currency is not supported by this account",
            Self::LimitReached => "gift purchase limit reached",
            Self::InsufficientFunds => "insufficient gift purchase balance",
            Self::Random => "secure random source failed",
            Self::Store(_) => "gift shop storage error",
        })
    }
}

impl std::error::Error for GiftShopError {}

impl From<PlayerStoreError> for GiftShopError {
    fn from(error: PlayerStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<rusqlite::Error> for GiftShopError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(PlayerStoreError::Storage(error))
    }
}

impl ShopGiftCatalog {
    pub fn bundled() -> Result<Self, GiftCatalogError> {
        Self::from_json(BUNDLED_GIFTS_JSON.as_bytes())
    }

    pub fn from_json(input: &[u8]) -> Result<Self, GiftCatalogError> {
        let document: GiftDocument =
            serde_json::from_slice(input).map_err(GiftCatalogError::Json)?;
        if document.schema_version != 1 {
            return Err(GiftCatalogError::Invalid(
                "unsupported schema_version".to_owned(),
            ));
        }
        if document.sources.is_empty() {
            return Err(GiftCatalogError::Invalid(
                "sources must not be empty".to_owned(),
            ));
        }
        if document.gifts.is_empty() {
            return Err(GiftCatalogError::Invalid(
                "gifts must not be empty".to_owned(),
            ));
        }
        let mut gifts = BTreeMap::new();
        for gift in document.gifts {
            gift.validate()?;
            if gifts.insert(gift.id, gift).is_some() {
                return Err(GiftCatalogError::Invalid("duplicate gift id".to_owned()));
            }
        }
        Ok(Self { gifts })
    }

    pub fn gifts(&self) -> impl Iterator<Item = &ShopGift> {
        self.gifts.values()
    }

    pub fn gift(&self, gift_id: u32) -> Option<&ShopGift> {
        self.gifts.get(&gift_id)
    }

    pub fn price_at(&self, gift_id: u32, now: i64) -> Result<u64, GiftShopError> {
        let gift = self.gift(gift_id).ok_or(GiftShopError::UnknownGift)?;
        gift.price_at(now)
            .map_err(|_| GiftShopError::UnsupportedGiftType)
    }

    pub fn purchase(
        &self,
        store: &mut PlayerStore,
        player: PlayerId,
        catalog: &Catalog,
        request: &GiftShopRequest,
        now: i64,
    ) -> Result<GiftPurchase, GiftShopError> {
        let gift = self
            .gift(request.gift_id)
            .ok_or(GiftShopError::UnknownGift)?;
        gift.validate_request(request, catalog)?;
        let unit_price = gift
            .price_at(now)
            .map_err(|_| GiftShopError::UnsupportedGiftType)?;
        let total_price = unit_price
            .checked_mul(u64::from(request.count))
            .ok_or(GiftShopError::InvalidQuantity)?;
        let currency = match gift.currency_type {
            1 => Some(Currency::StarCoins),
            2 => Some(Currency::RawStones),
            3 if total_price == 0 => None,
            3 => return Err(GiftShopError::UnsupportedCurrency),
            _ => return Err(GiftShopError::UnsupportedCurrency),
        };
        let selected_ids = request.select_id.into_iter().collect::<Vec<_>>();
        let grant = gift.resolve_grant(request, catalog)?;
        let window = gift.purchase_window(now);
        let transaction = store.begin_immediate()?;
        let enabled: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM players WHERE id = ?1 AND enabled = 1)",
            params![player.get()],
            |row| row.get(0),
        )?;
        if !enabled {
            return Err(GiftShopError::Store(PlayerStoreError::NotFound));
        }
        let purchased_before = if let Some(key) = &window.storage_key {
            transaction
                .query_row(
                    "SELECT purchased FROM player_gift_purchases
                      WHERE player_id = ?1 AND gift_id = ?2 AND period_key = ?3",
                    params![player.get(), gift.id, key],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
        } else {
            0
        };
        let purchased_before =
            u32::try_from(purchased_before).map_err(|_| GiftShopError::InvalidQuantity)?;
        let purchased_after = purchased_before
            .checked_add(request.count)
            .ok_or(GiftShopError::InvalidQuantity)?;
        if let Some(limit) = window.limit
            && purchased_after > limit
        {
            return Err(GiftShopError::LimitReached);
        }
        if let Some(key) = &window.storage_key {
            transaction.execute(
                "INSERT INTO player_gift_purchases
                     (player_id, gift_id, period_key, purchased)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (player_id, gift_id, period_key)
                 DO UPDATE SET purchased = purchased + excluded.purchased",
                params![player.get(), gift.id, key, request.count],
            )?;
        }
        if let Some(currency) = currency {
            let amount = i64::try_from(total_price)
                .map_err(|_| GiftShopError::Store(PlayerStoreError::InvalidBalance))?;
            transaction.execute(
                "INSERT OR IGNORE INTO player_currency_accounts
                     (player_id, currency, balance, unlimited)
                 VALUES (?1, ?2, 0, 0)",
                params![player.get(), currency.as_str()],
            )?;
            let changed = transaction.execute(
                "UPDATE player_currency_accounts
                    SET balance = CASE WHEN unlimited THEN balance ELSE balance - ?3 END
                  WHERE player_id = ?1 AND currency = ?2
                        AND (unlimited OR balance >= ?3)",
                params![player.get(), currency.as_str(), amount],
            )?;
            if changed == 0 {
                return Err(GiftShopError::InsufficientFunds);
            }
        }
        for ((kind, type_id), amount) in &grant.items {
            let amount = i64::try_from(*amount)
                .map_err(|_| GiftShopError::Store(PlayerStoreError::InvalidBalance))?;
            transaction.execute(
                "INSERT INTO player_owned_items
                     (player_id, kind, type_id, amount)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (player_id, kind, type_id)
                 DO UPDATE SET amount = amount + excluded.amount",
                params![player.get(), kind.as_str(), type_id, amount],
            )?;
        }
        for (currency, amount) in [
            (Currency::StarCoins, grant.star_coins),
            (Currency::RawStones, grant.raw_stones),
        ] {
            if amount == 0 {
                continue;
            }
            let amount = i64::try_from(amount)
                .map_err(|_| GiftShopError::Store(PlayerStoreError::InvalidBalance))?;
            transaction.execute(
                "INSERT INTO player_currency_accounts
                     (player_id, currency, balance, unlimited)
                 VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT (player_id, currency)
                 DO UPDATE SET balance = balance + excluded.balance",
                params![player.get(), currency.as_str(), amount],
            )?;
        }
        transaction.commit()?;
        Ok(GiftPurchase {
            gift_id: gift.id,
            purchased_after,
            client_buy_time: window.client_time,
            currency,
            total_price,
            selected_ids,
            reward_ids: grant.reward_ids.into_iter().collect(),
            items: grant
                .items
                .into_iter()
                .map(|((kind, type_id), amount)| {
                    let amount = u32::try_from(amount).unwrap_or(u32::MAX);
                    (CatalogItem { kind, type_id }, amount)
                })
                .collect(),
            star_coins: grant.star_coins,
            raw_stones: grant.raw_stones,
        })
    }

    pub fn validate_against(&self, catalog: &Catalog) -> Result<(), GiftCatalogError> {
        for gift in self.gifts.values() {
            for reward in &gift.fixed_rewards {
                reward.validate_catalog(catalog).map_err(|_| {
                    GiftCatalogError::Invalid(format!(
                        "gift {} fixed reward {} is absent from the catalog",
                        gift.id, reward.reward_id
                    ))
                })?;
            }
            for reward in &gift.random_rewards {
                reward.definition().validate_catalog(catalog).map_err(|_| {
                    GiftCatalogError::Invalid(format!(
                        "gift {} random reward {} is absent from the catalog",
                        gift.id, reward.reward_id
                    ))
                })?;
            }
            for block in &gift.select_blocks {
                if !catalog.contains(block.kind, block.type_id) {
                    return Err(GiftCatalogError::Invalid(format!(
                        "gift {} selectable block {} is absent from the catalog",
                        gift.id, block.block_id
                    )));
                }
            }
        }
        Ok(())
    }
}

impl ShopGift {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn gift_type(&self) -> u8 {
        self.gift_type
    }

    pub fn currency_type(&self) -> u8 {
        self.currency_type
    }

    pub fn limit_buy_type(&self) -> u8 {
        self.limit_buy_type
    }

    pub fn limit_buy_count(&self) -> u32 {
        self.limit_buy_count
    }

    pub fn init_limit_buy_count(&self) -> Option<u32> {
        self.init_limit_buy_count
    }

    pub fn limit_buy_add(&self) -> Option<u32> {
        self.limit_buy_add
    }

    pub fn fixed_rewards(&self) -> &[RewardDefinition] {
        &self.fixed_rewards
    }

    pub fn random_rewards(&self) -> &[RandomReward] {
        &self.random_rewards
    }

    pub fn select_blocks(&self) -> &[SelectBlock] {
        &self.select_blocks
    }

    fn validate(&self) -> Result<(), GiftCatalogError> {
        if self.id == 0 {
            return Err(GiftCatalogError::Invalid(
                "gift id must be positive".to_owned(),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {} name is empty",
                self.id
            )));
        }
        if !(1..=4).contains(&self.gift_type) {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {} has unsupported type {}",
                self.id, self.gift_type
            )));
        }
        let expected_currency = match self.currency_type {
            1 => "star_coins",
            2 => "raw_stones",
            3 => "coin",
            _ => {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} has unsupported currency",
                    self.id
                )));
            }
        };
        if self.currency != expected_currency {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {} currency name/type differ",
                self.id
            )));
        }
        if !matches!(self.limit_buy_type, 0 | 1 | 2 | 3 | 4 | 5 | 6) {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {} has unsupported limit type",
                self.id
            )));
        }
        if self.limit_buy_type != 0 && self.limit_buy_count == 0 {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {} has zero purchase limit",
                self.id
            )));
        }
        match self.limit_buy_type {
            6 => {
                let Some(initial) = self.init_limit_buy_count else {
                    return Err(GiftCatalogError::Invalid(format!(
                        "gift {} daily-increasing limit has no initial count",
                        self.id
                    )));
                };
                let Some(increment) = self.limit_buy_add else {
                    return Err(GiftCatalogError::Invalid(format!(
                        "gift {} daily-increasing limit has no daily increment",
                        self.id
                    )));
                };
                if initial == 0 || initial > self.limit_buy_count || increment == 0 {
                    return Err(GiftCatalogError::Invalid(format!(
                        "gift {} daily-increasing limit is invalid",
                        self.id
                    )));
                }
            }
            _ => {}
        }
        match (
            &self.discount_start_date,
            &self.discount_end_date,
            self.discount_buy_cost,
        ) {
            (Some(start), Some(end), Some(_)) => {
                let start = parse_local_datetime(start).ok_or_else(|| {
                    GiftCatalogError::Invalid(format!("gift {} discount start is invalid", self.id))
                })?;
                let end = parse_local_datetime(end).ok_or_else(|| {
                    GiftCatalogError::Invalid(format!("gift {} discount end is invalid", self.id))
                })?;
                if start >= end {
                    return Err(GiftCatalogError::Invalid(format!(
                        "gift {} discount interval is empty",
                        self.id
                    )));
                }
            }
            (None, None, None) => {}
            _ => {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} discount fields are incomplete",
                    self.id
                )));
            }
        }
        let mut reward_ids = BTreeSet::new();
        for reward in &self.fixed_rewards {
            reward.validate(self.id)?;
            if !reward_ids.insert(reward.reward_id) {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} repeats a fixed reward",
                    self.id
                )));
            }
        }
        for reward in &self.random_rewards {
            reward.definition().validate(self.id)?;
            if reward.weight == 0 {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} has a zero random weight",
                    self.id
                )));
            }
        }
        let mut block_ids = BTreeSet::new();
        for block in &self.select_blocks {
            if block.block_id == 0
                || block.type_id == 0
                || block.category == 0
                || block.name.trim().is_empty()
                || block.kind != ItemKind::BlockItem
            {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} has an invalid selectable block",
                    self.id
                )));
            }
            if !block_ids.insert(block.block_id) {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {} repeats a selectable block",
                    self.id
                )));
            }
        }
        match self.gift_type {
            1 if self.fixed_rewards.is_empty() => Err(GiftCatalogError::Invalid(format!(
                "gift {} type 1 has no fixed rewards",
                self.id
            ))),
            2 if self.random_rewards.is_empty() => Err(GiftCatalogError::Invalid(format!(
                "gift {} type 2 has no random rewards",
                self.id
            ))),
            4 if self.select_blocks.is_empty() => Err(GiftCatalogError::Invalid(format!(
                "gift {} type 4 has no selectable blocks",
                self.id
            ))),
            _ => Ok(()),
        }
    }

    fn validate_request(
        &self,
        request: &GiftShopRequest,
        catalog: &Catalog,
    ) -> Result<(), GiftShopError> {
        if request.count == 0 || request.count > MAX_GIFT_PURCHASE_COUNT {
            return Err(GiftShopError::InvalidQuantity);
        }
        if request.buy_type > 3 {
            return Err(GiftShopError::InvalidBuyType);
        }
        match (request.operation, self.gift_type) {
            (GiftOperation::Normal, 1) | (GiftOperation::Random, 2) => {}
            (GiftOperation::Select, 4) => {
                if request.count != 1 {
                    return Err(GiftShopError::InvalidQuantity);
                }
                let selected = request.select_id.ok_or(GiftShopError::InvalidSelection)?;
                let block = self
                    .select_blocks
                    .iter()
                    .find(|block| block.block_id == selected)
                    .ok_or(GiftShopError::InvalidSelection)?;
                if !catalog.contains(block.kind, block.type_id) {
                    return Err(GiftShopError::InvalidSelection);
                }
            }
            (_, 3) => return Err(GiftShopError::UnsupportedGiftType),
            _ => return Err(GiftShopError::WrongOperation),
        }
        for reward in &self.fixed_rewards {
            reward.validate_catalog(catalog)?;
        }
        for reward in &self.random_rewards {
            reward.definition().validate_catalog(catalog)?;
        }
        Ok(())
    }

    fn price_at(&self, now: i64) -> Result<u64, GiftCatalogError> {
        let discount = match (
            &self.discount_start_date,
            &self.discount_end_date,
            self.discount_buy_cost,
        ) {
            (Some(start), Some(end), Some(price)) => {
                let start = parse_local_datetime(start)
                    .ok_or_else(|| GiftCatalogError::Invalid("discount start".to_owned()))?;
                let end = parse_local_datetime(end)
                    .ok_or_else(|| GiftCatalogError::Invalid("discount end".to_owned()))?;
                (start <= now && now <= end).then_some(price)
            }
            _ => None,
        };
        Ok(discount.unwrap_or(self.normal_buy_cost))
    }

    fn purchase_window(&self, now: i64) -> PurchaseWindow {
        let local = now.saturating_add(SINGAPORE_OFFSET_SECONDS);
        let day = local.div_euclid(86_400);
        let day_index = day.saturating_sub(RELATIVE_TIME_BASE_DAYS).max(0) + 1;
        match self.limit_buy_type {
            0 => PurchaseWindow {
                storage_key: None,
                client_time: 0,
                limit: None,
            },
            1 => PurchaseWindow {
                storage_key: Some("all".to_owned()),
                client_time: 0,
                limit: Some(self.limit_buy_count),
            },
            2 => {
                let month_index = relative_month_index(day);
                PurchaseWindow {
                    storage_key: Some(format!("m{month_index}")),
                    client_time: u32::try_from(month_index).unwrap_or(u32::MAX),
                    limit: Some(self.limit_buy_count),
                }
            }
            3 => PurchaseWindow {
                storage_key: Some(format!("d{day_index}")),
                client_time: u32::try_from(day_index).unwrap_or(u32::MAX),
                limit: Some(self.limit_buy_count),
            },
            4 => PurchaseWindow {
                storage_key: None,
                client_time: 0,
                limit: None,
            },
            5 => {
                let week_index = (day_index - 1) / 7 + 1;
                PurchaseWindow {
                    storage_key: Some(format!("w{week_index}")),
                    client_time: u32::try_from(week_index).unwrap_or(u32::MAX),
                    limit: Some(self.limit_buy_count),
                }
            }
            6 => {
                let month_index = relative_month_index(day);
                let (_, _, day_of_month) = civil_date(day);
                let initial = u64::from(self.init_limit_buy_count.unwrap_or(1));
                let increment = u64::from(self.limit_buy_add.unwrap_or(0));
                let limit = initial
                    .saturating_add(increment.saturating_mul(day_of_month.saturating_sub(1) as u64))
                    .min(u64::from(self.limit_buy_count));
                PurchaseWindow {
                    storage_key: Some(format!("m{month_index}")),
                    client_time: u32::try_from(month_index).unwrap_or(u32::MAX),
                    limit: Some(u32::try_from(limit).unwrap_or(u32::MAX)),
                }
            }
            _ => PurchaseWindow {
                storage_key: None,
                client_time: 0,
                limit: None,
            },
        }
    }

    fn resolve_grant(
        &self,
        request: &GiftShopRequest,
        catalog: &Catalog,
    ) -> Result<Grant, GiftShopError> {
        let mut grant = Grant::default();
        match request.operation {
            GiftOperation::Normal => {
                for _ in 0..request.count {
                    for reward in &self.fixed_rewards {
                        grant.add(reward)?;
                    }
                }
            }
            GiftOperation::Random => {
                for _ in 0..request.count {
                    for reward in &self.fixed_rewards {
                        grant.add(reward)?;
                    }
                    let mut bytes = [0u8; 8];
                    getrandom::fill(&mut bytes).map_err(|_| GiftShopError::Random)?;
                    let random = self
                        .choose_random_from_instance(u64::from_le_bytes(bytes))?
                        .definition();
                    grant.add(&random)?;
                }
            }
            GiftOperation::Select => {
                let selected = request.select_id.ok_or(GiftShopError::InvalidSelection)?;
                let block = self
                    .select_blocks
                    .iter()
                    .find(|block| block.block_id == selected)
                    .ok_or(GiftShopError::InvalidSelection)?;
                if !catalog.contains(block.kind, block.type_id) {
                    return Err(GiftShopError::InvalidSelection);
                }
                grant.add_item(block.kind, block.type_id, 1)?;
            }
        }
        if grant.coin != 0 {
            return Err(GiftShopError::UnsupportedCurrency);
        }
        Ok(grant)
    }

    fn choose_random_from_instance(
        &self,
        random_word: u64,
    ) -> Result<&RandomReward, GiftShopError> {
        let total = self
            .random_rewards
            .iter()
            .try_fold(0u64, |total, reward| {
                total.checked_add(u64::from(reward.weight))
            })
            .ok_or(GiftShopError::Random)?;
        if total == 0 {
            return Err(GiftShopError::Random);
        }
        let mut roll = random_word % total;
        for reward in &self.random_rewards {
            let weight = u64::from(reward.weight);
            if roll < weight {
                return Ok(reward);
            }
            roll -= weight;
        }
        Err(GiftShopError::Random)
    }
}

impl RewardDefinition {
    fn validate(&self, gift_id: u32) -> Result<(), GiftCatalogError> {
        if self.reward_id == 0 {
            return Err(GiftCatalogError::Invalid(format!(
                "gift {gift_id} has a zero reward id"
            )));
        }
        for item in &self.items {
            if item.type_id == 0
                || item.amount == 0
                || item.category == 0
                || item.name.trim().is_empty()
            {
                return Err(GiftCatalogError::Invalid(format!(
                    "gift {gift_id} reward {} has an invalid item",
                    self.reward_id
                )));
            }
        }
        Ok(())
    }

    fn validate_catalog(&self, catalog: &Catalog) -> Result<(), GiftShopError> {
        for item in &self.items {
            if !catalog.contains(item.kind, item.type_id) {
                return Err(GiftShopError::InvalidSelection);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Grant {
    items: BTreeMap<(ItemKind, u32), u64>,
    reward_ids: Vec<u32>,
    star_coins: u64,
    raw_stones: u64,
    coin: u64,
}

impl Grant {
    fn add(&mut self, reward: &RewardDefinition) -> Result<(), GiftShopError> {
        if !self.reward_ids.contains(&reward.reward_id) {
            self.reward_ids.push(reward.reward_id);
        }
        self.star_coins = self
            .star_coins
            .checked_add(reward.star_coins)
            .ok_or(GiftShopError::InvalidQuantity)?;
        self.raw_stones = self
            .raw_stones
            .checked_add(reward.raw_stones)
            .ok_or(GiftShopError::InvalidQuantity)?;
        self.coin = self
            .coin
            .checked_add(reward.coin)
            .ok_or(GiftShopError::InvalidQuantity)?;
        for item in &reward.items {
            self.add_item(item.kind, item.type_id, item.amount)?;
        }
        Ok(())
    }

    fn add_item(&mut self, kind: ItemKind, type_id: u32, amount: u32) -> Result<(), GiftShopError> {
        let total = self
            .items
            .entry((kind, type_id))
            .or_default()
            .checked_add(u64::from(amount))
            .ok_or(GiftShopError::InvalidQuantity)?;
        self.items.insert((kind, type_id), total);
        Ok(())
    }
}

impl GiftShopRequest {
    pub fn parse(op_name: &str, args: &[u64]) -> Result<Option<Self>, GiftShopError> {
        let operation = match op_name {
            "RequestNormalBuyGift" => GiftOperation::Normal,
            "RequestRandomBuyGift" => GiftOperation::Random,
            "RequestSelectBuyGift" => GiftOperation::Select,
            _ => return Ok(None),
        };
        if args.len() != 3 {
            return Err(GiftShopError::InvalidQuantity);
        }
        let gift_id = u32::try_from(args[0]).map_err(|_| GiftShopError::UnknownGift)?;
        let buy_type = u8::try_from(args[2]).map_err(|_| GiftShopError::InvalidBuyType)?;
        let (count, select_id) = match operation {
            GiftOperation::Normal | GiftOperation::Random => {
                let count = u32::try_from(args[1]).map_err(|_| GiftShopError::InvalidQuantity)?;
                (count, None)
            }
            GiftOperation::Select => {
                let select_id =
                    u32::try_from(args[1]).map_err(|_| GiftShopError::InvalidSelection)?;
                (1, Some(select_id))
            }
        };
        Ok(Some(Self {
            operation,
            gift_id,
            count,
            buy_type,
            select_id,
        }))
    }
}

fn parse_local_datetime(text: &str) -> Option<i64> {
    let mut date_time = text.split_whitespace();
    let date = date_time.next()?;
    let time = date_time.next()?;
    if date_time.next().is_some() {
        return None;
    }
    let mut date = date.split('.');
    let year = date.next()?.parse::<i64>().ok()?;
    let month = date.next()?.parse::<i64>().ok()?;
    let day = date.next()?.parse::<i64>().ok()?;
    if date.next().is_some() || !valid_date(year, month, day) {
        return None;
    }
    let mut time = time.split(':');
    let hour = time.next()?.parse::<i64>().ok()?;
    let minute = time.next()?.parse::<i64>().ok()?;
    let second = time.next()?.parse::<i64>().ok()?;
    if time.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let seconds = days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    seconds.checked_sub(SINGAPORE_OFFSET_SECONDS)
}

fn relative_month_index(local_day: i64) -> i64 {
    let (year, month, _) = civil_date(local_day);
    (year - 2004)
        .saturating_mul(12)
        .saturating_add(month - 1)
        .max(0)
}

fn valid_date(year: i64, month: i64, day: i64) -> bool {
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return false;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=days).contains(&day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_date(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}


