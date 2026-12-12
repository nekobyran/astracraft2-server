//! Original account inventory, currency and cosmetic field codec.

use crate::fields::{self, FieldError};
use crate::trial_messages::PaintingData;
use crate::wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InventoryItem {
    pub guid: u64,
    pub type_id: u32,
    pub amount: u32,
    pub init_time: u32,
    pub unlocked: u32,
    pub expired_time: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountRequest {
    GeographicRanklist(Vec<u64>),
    UseProfile(u32),
    UnlockProfile(u32),
    UnlockPainting(u32),
    UnlockColors(Vec<u32>),
    BuyBlock(u32),
    BuyShop { shop_type: u8, item_ids: Vec<u32> },
    SetCombatEmoji(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountRequestError;

struct Reader<'a> {
    input: &'a [u8],
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, AccountRequestError> {
        let (value, used) = fields::read_u8(self.input).ok_or(AccountRequestError)?;
        self.input = &self.input[used..];
        Ok(value)
    }
    fn u32(&mut self) -> Result<u32, AccountRequestError> {
        let (value, used) = fields::read_u32(self.input).ok_or(AccountRequestError)?;
        self.input = &self.input[used..];
        Ok(value)
    }
    fn u64(&mut self) -> Result<u64, AccountRequestError> {
        let (value, used) = fields::read_u64(self.input).ok_or(AccountRequestError)?;
        self.input = &self.input[used..];
        Ok(value)
    }
    fn string(&mut self) -> Result<Vec<u8>, AccountRequestError> {
        let (value, used) = fields::read_string(self.input).ok_or(AccountRequestError)?;
        self.input = &self.input[used..];
        Ok(value)
    }
    fn count(&mut self, element_size: usize) -> Result<usize, AccountRequestError> {
        let (length, used) = fields::decode_uleb32(self.input).ok_or(AccountRequestError)?;
        self.input = &self.input[used..];
        if length > self.input.len() / element_size {
            return Err(AccountRequestError);
        }
        Ok(length)
    }
    fn u32_array(&mut self) -> Result<Vec<u32>, AccountRequestError> {
        let length = self.count(4)?;
        (0..length).map(|_| self.u32()).collect()
    }
    fn u64_array(&mut self) -> Result<Vec<u64>, AccountRequestError> {
        let length = self.count(8)?;
        (0..length).map(|_| self.u64()).collect()
    }
}

/// Unknown IDs remain owned by the existing game dispatcher. Known requests
/// consume exactly their declared native fields, including unused quote data.
pub fn decode_account_request(
    id: u16,
    payload: &[u8],
) -> Result<Option<AccountRequest>, AccountRequestError> {
    let mut r = Reader { input: payload };
    let request = match id {
        5665 => AccountRequest::GeographicRanklist(r.u64_array()?),
        4815 => AccountRequest::UseProfile(r.u32()?),
        4816 => AccountRequest::UnlockProfile(r.u32()?),
        4604 => AccountRequest::UnlockPainting(r.u32()?),
        4605 => AccountRequest::UnlockColors(r.u32_array()?),
        5666 => AccountRequest::SetCombatEmoji(
            String::from_utf8(r.string()?).map_err(|_| AccountRequestError)?,
        ),
        5023 => {
            r.string()?; // block_theme_type
            let block = r.u32()?;
            r.u32()?; // currency_buy_type
            r.u32()?; // currency_buy_index
            AccountRequest::BuyBlock(block)
        }
        5021 => {
            r.string()?; // date_str
            r.string()?; // weekly_str
            let shop_type = r.u8()?;
            let item_ids = r.u32_array()?;
            r.u64()?; // client quote is not a server price
            r.u64()?; // coupon_guid
            AccountRequest::BuyShop {
                shop_type,
                item_ids,
            }
        }
        _ => return Ok(None),
    };
    if !r.input.is_empty() {
        return Err(AccountRequestError);
    }
    Ok(Some(request))
}

/// The private server has no geographic leaderboard. Rank zero is the original
/// client's explicit no-rank branch; no location or placing is fabricated.
pub fn encode_geographic_no_rank(guids: &[u64]) -> Result<Vec<u8>, FieldError> {
    #[derive(serde::Serialize)]
    struct NoRank {
        rank_num: u8,
    }
    let data: std::collections::BTreeMap<_, _> = guids
        .iter()
        .map(|guid| (guid.to_string(), NoRank { rank_num: 0 }))
        .collect();
    let json = serde_json::to_vec(&data).expect("fixed integer no-rank records serialize");
    let mut out = message(3641);
    out.extend(fields::encode_string(&json)?);
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CombatEmojiSettings {
    pub is_open: bool,
    pub selected_round: u32,
    pub rounds: Vec<(u32, Vec<u32>)>,
}

/// Original `str(dict)` settings: string keys i_o/i_s/i_t, with an integer-keyed
/// round dictionary inside i_t. This parser never evaluates Python expressions.
pub fn parse_combat_emoji_set(literal: &str) -> Result<CombatEmojiSettings, AccountRequestError> {
    struct LiteralReader<'a>(&'a [u8]);
    impl LiteralReader<'_> {
        fn whitespace(&mut self) {
            while self.0.first().is_some_and(u8::is_ascii_whitespace) {
                self.0 = &self.0[1..];
            }
        }
        fn take(&mut self, expected: u8) -> bool {
            self.whitespace();
            if self.0.first() == Some(&expected) {
                self.0 = &self.0[1..];
                true
            } else {
                false
            }
        }
        fn require(&mut self, expected: u8) -> Result<(), AccountRequestError> {
            if self.take(expected) {
                Ok(())
            } else {
                Err(AccountRequestError)
            }
        }
        fn integer(&mut self) -> Result<u32, AccountRequestError> {
            self.whitespace();
            let length = self
                .0
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if length == 0 {
                return Err(AccountRequestError);
            }
            let mut value = 0u32;
            for byte in &self.0[..length] {
                value = value
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(u32::from(*byte - b'0')))
                    .ok_or(AccountRequestError)?;
            }
            self.0 = &self.0[length..];
            Ok(value)
        }
        fn key(&mut self) -> Result<String, AccountRequestError> {
            self.whitespace();
            let quote = *self.0.first().ok_or(AccountRequestError)?;
            if quote != b'\'' && quote != b'"' {
                return Err(AccountRequestError);
            }
            self.0 = &self.0[1..];
            let end = self
                .0
                .iter()
                .position(|byte| *byte == quote)
                .ok_or(AccountRequestError)?;
            let key = std::str::from_utf8(&self.0[..end])
                .map_err(|_| AccountRequestError)?
                .to_owned();
            self.0 = &self.0[end + 1..];
            Ok(key)
        }
        fn flag(&mut self) -> Result<bool, AccountRequestError> {
            self.whitespace();
            if self.0.starts_with(b"True") {
                self.0 = &self.0[4..];
                return Ok(true);
            }
            if self.0.starts_with(b"False") {
                self.0 = &self.0[5..];
                return Ok(false);
            }
            Ok(self.integer()? != 0)
        }
        fn rounds(&mut self) -> Result<Vec<(u32, Vec<u32>)>, AccountRequestError> {
            self.require(b'{')?;
            let mut rounds = Vec::new();
            if !self.take(b'}') {
                loop {
                    let round = self.integer()?;
                    self.require(b':')?;
                    self.require(b'[')?;
                    let mut emojis = Vec::new();
                    if !self.take(b']') {
                        loop {
                            emojis.push(self.integer()?);
                            if self.take(b']') {
                                break;
                            }
                            self.require(b',')?;
                            if self.take(b']') {
                                break;
                            }
                        }
                    }
                    rounds.push((round, emojis));
                    if self.take(b'}') {
                        break;
                    }
                    self.require(b',')?;
                    if self.take(b'}') {
                        break;
                    }
                }
            }
            Ok(rounds)
        }
    }
    let mut r = LiteralReader(literal.as_bytes());
    r.whitespace();
    if r.0.is_empty() {
        return Ok(CombatEmojiSettings {
            is_open: true,
            selected_round: 4,
            rounds: Vec::new(),
        });
    }
    r.require(b'{')?;
    let mut settings = CombatEmojiSettings {
        is_open: false,
        selected_round: 4,
        rounds: Vec::new(),
    };
    if !r.take(b'}') {
        loop {
            let key = r.key()?;
            r.require(b':')?;
            match key.as_str() {
                "i_o" => settings.is_open = r.flag()?,
                "i_s" => settings.selected_round = r.integer()?,
                "i_t" => settings.rounds = r.rounds()?,
                _ => return Err(AccountRequestError),
            }
            if r.take(b'}') {
                break;
            }
            r.require(b',')?;
            if r.take(b'}') {
                break;
            }
        }
    }
    r.whitespace();
    if !r.0.is_empty() {
        return Err(AccountRequestError);
    }
    Ok(settings)
}

pub fn encode_combat_emoji_set(literal: &str) -> Result<Vec<u8>, FieldError> {
    let mut out = message(3643);
    out.extend(fields::encode_string(literal.as_bytes())?);
    Ok(out)
}

fn message(id: u16) -> Vec<u8> {
    wire::encode_message_id(id).expect("original message id")
}

fn count(out: &mut Vec<u8>, length: usize) -> Result<(), FieldError> {
    if length >= 0x8000_0000 {
        return Err(FieldError::ArrayTooLong);
    }
    out.extend(fields::encode_uleb32(length));
    Ok(())
}

pub fn encode_cash_sync(
    cash: i32,
    gem: i32,
    coin: i32,
    free_coin: i32,
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(660);
    for value in [cash, gem, coin, free_coin] {
        out.extend(fields::encode_i32(value));
    }
    Ok(out)
}

pub fn encode_inventory_sync(page: u32, items: &[InventoryItem]) -> Result<Vec<u8>, FieldError> {
    encode_inventory_page(650, page, items)
}

pub fn encode_inventory_add(page: u32, items: &[InventoryItem]) -> Result<Vec<u8>, FieldError> {
    encode_inventory_page(651, page, items)
}

fn encode_inventory_page(
    id: u16,
    page: u32,
    items: &[InventoryItem],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(id);
    out.extend(fields::encode_u32(page));
    count(&mut out, items.len())?;
    for item in items {
        out.extend(fields::encode_u64(item.guid));
        for value in [
            item.type_id,
            item.amount,
            item.init_time,
            item.unlocked,
            item.expired_time,
        ] {
            out.extend(fields::encode_u32(value));
        }
    }
    Ok(out)
}

pub fn encode_shop_buy_success(shop_type: u8, ids: &[u32]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1632);
    out.push(shop_type);
    count(&mut out, ids.len())?;
    for id in ids {
        out.extend(fields::encode_u32(*id));
    }
    Ok(out)
}

/// One `shop_goods_data { index:uint32, type_ids:uint32[] }` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShopGoods {
    pub index: u32,
    pub type_ids: Vec<u32>,
}

fn shop_goods(out: &mut Vec<u8>, goods: &[ShopGoods]) -> Result<(), FieldError> {
    count(out, goods.len())?;
    for item in goods {
        out.extend(fields::encode_u32(item.index));
        count(out, item.type_ids.len())?;
        for type_id in &item.type_ids {
            out.extend(fields::encode_u32(*type_id));
        }
    }
    Ok(())
}

/// Game1631 `c_shop_sync`, in the recovered IDL field order.
pub fn encode_shop_sync(
    date_str: &str,
    weekly_str: &str,
    daily_rewarded_rday: u32,
    today_bought_items: &[u32],
    daily_goods: &[ShopGoods],
    featured_goods: &[ShopGoods],
    featured_goods_price: &[ShopGoods],
    limited_goods_list: &[ShopGoods],
    limited_goods_price_list: &[ShopGoods],
    limited_goods_count_time: &[u32],
    limited_goods_discount_count_time: &[u32],
    limited_name_desc_list: &[String],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1631);
    out.extend(fields::encode_string(date_str.as_bytes())?);
    out.extend(fields::encode_string(weekly_str.as_bytes())?);
    out.extend(fields::encode_u32(daily_rewarded_rday));
    count(&mut out, today_bought_items.len())?;
    for item in today_bought_items {
        out.extend(fields::encode_u32(*item));
    }
    shop_goods(&mut out, daily_goods)?;
    shop_goods(&mut out, featured_goods)?;
    shop_goods(&mut out, featured_goods_price)?;
    shop_goods(&mut out, limited_goods_list)?;
    shop_goods(&mut out, limited_goods_price_list)?;
    count(&mut out, limited_goods_count_time.len())?;
    for value in limited_goods_count_time {
        out.extend(fields::encode_u32(*value));
    }
    count(&mut out, limited_goods_discount_count_time.len())?;
    for value in limited_goods_discount_count_time {
        out.extend(fields::encode_u32(*value));
    }
    count(&mut out, limited_name_desc_list.len())?;
    for value in limited_name_desc_list {
        out.extend(fields::encode_string(value.as_bytes())?);
    }
    Ok(out)
}

/// Game1635 `c_shop_gacha_sync`. The fragment-shop panel resolves
/// `date_str` through `info_gacha_exchange_turns` and
/// `info_gacha_exchange_module_turns`, then renders the matching locally
/// bundled item pools. No item IDs are carried by this message.
pub fn encode_shop_gacha_sync(
    date_str: &str,
    gacha_ids: &[u32],
    end_time_list: &[u64],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1635);
    out.extend(fields::encode_string(date_str.as_bytes())?);
    count(&mut out, gacha_ids.len())?;
    for id in gacha_ids {
        out.extend(fields::encode_u32(*id));
    }
    count(&mut out, end_time_list.len())?;
    for end_time in end_time_list {
        out.extend(fields::encode_u64(*end_time));
    }
    Ok(out)
}

pub fn encode_block_buy_success(block: u32) -> Vec<u8> {
    let mut out = message(1634);
    out.extend(fields::encode_u32(block));
    out
}

pub fn encode_block_unlock_sync(block_types: &[u32]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1550);
    count(&mut out, block_types.len())?;
    for value in block_types {
        out.extend(fields::encode_u32(*value));
    }
    out.extend([0, 0]); // new_blocks and expire_blocks are independently empty.
    Ok(out)
}

pub fn encode_theme_sync(themes: &[String]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(2061);
    count(&mut out, themes.len())?;
    for theme in themes {
        out.extend(fields::encode_string(theme.as_bytes())?);
    }
    out.push(0); // promote_themes
    Ok(out)
}

pub fn encode_self_skin(
    skins: &[(u64, u8)],
    paintings: &[PaintingData],
) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1180);
    count(&mut out, skins.len())?;
    for (id, state) in skins {
        out.extend(fields::encode_u64(*id));
        out.push(*state);
    }
    count(&mut out, paintings.len())?;
    for painting in paintings {
        out.extend(fields::encode_u32(painting.type_id));
        count(&mut out, painting.colors.len())?;
        for color in &painting.colors {
            out.extend(fields::encode_u32(*color));
        }
    }
    Ok(out)
}

/// Game1181 `c_add_skin { skin_ids:uint32[] }`: the module skins the client may
/// equip in the garage appearance tab.
pub fn encode_add_skin(skin_ids: &[u32]) -> Result<Vec<u8>, FieldError> {
    let mut out = message(1181);
    count(&mut out, skin_ids.len())?;
    for id in skin_ids {
        out.extend(fields::encode_u32(*id));
    }
    Ok(out)
}

pub fn encode_equipment_change(skin_id: u32, equipped: bool) -> Vec<u8> {
    let mut out = message(if equipped { 1183 } else { 1184 });
    out.extend(fields::encode_u32(skin_id));
    out
}

pub fn encode_profile_item(
    player: u64,
    type_id: u32,
    kind: crate::catalog::ItemKind,
) -> Option<Vec<u8>> {
    use crate::catalog::ItemKind;
    let mut out = match kind {
        ItemKind::Avatar | ItemKind::AvatarFrame => {
            let mut out = message(1);
            out.extend(fields::encode_u64(player));
            out.extend(fields::encode_u16(if kind == ItemKind::Avatar {
                2
            } else {
                3
            }));
            out
        }
        ItemKind::ChatFrame => message(3361),
        ItemKind::BackgroundWall => message(3362),
        _ => return None,
    };
    out.extend(fields::encode_u32(type_id));
    Some(out)
}


