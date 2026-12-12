//! Local economy semantics. Unlimited spending is a persisted account policy.

use crate::catalog::{Catalog, CatalogItem, ItemKind};
use crate::economy_messages::{self, AccountRequest};
use crate::players::{PlayerId, PlayerStore, PlayerStoreError};

/// Account RPC entry for the original private-server client. Full ownership
/// makes a repeated unlock/purchase an idempotent confirmation of a persistent
/// entitlement. A client quote never grants an item or determines its price.
pub fn handle_account_request(
    store: &mut PlayerStore,
    player: PlayerId,
    catalog: &Catalog,
    id: u16,
    payload: &[u8],
) -> Result<Option<Vec<Vec<u8>>>, PlayerStoreError> {
    let Some(request) = economy_messages::decode_account_request(id, payload)
        .map_err(|_| PlayerStoreError::InvalidAccountRequest)?
    else {
        return Ok(None);
    };
    let inventory = store.account_inventory(player)?;
    let profile_kinds = [
        ItemKind::Avatar,
        ItemKind::AvatarFrame,
        ItemKind::ChatFrame,
        ItemKind::BackgroundWall,
    ];
    let find = |type_id: u32, kinds: &[ItemKind]| -> Result<CatalogItem, PlayerStoreError> {
        catalog
            .items()
            .iter()
            .copied()
            .find(|item| item.type_id == type_id && kinds.contains(&item.kind))
            .ok_or(PlayerStoreError::UnknownItem)
    };
    let mut messages = Vec::new();
    let items = match request {
        AccountRequest::GeographicRanklist(guids) => {
            return Ok(Some(vec![economy_messages::encode_geographic_no_rank(
                &guids,
            )?]));
        }
        AccountRequest::SetCombatEmoji(literal) => {
            let settings = economy_messages::parse_combat_emoji_set(&literal)
                .map_err(|_| PlayerStoreError::InvalidAccountRequest)?;
            for (_, ids) in settings.rounds {
                for type_id in ids {
                    if type_id == 0 {
                        continue;
                    }
                    let item = find(type_id, &[ItemKind::CombatEmoji])?;
                    if !inventory.owns(catalog, item) {
                        return Err(PlayerStoreError::ItemNotOwned);
                    }
                }
            }
            store.save_combat_emoji_set(player, &literal)?;
            return Ok(Some(vec![economy_messages::encode_combat_emoji_set(
                &literal,
            )?]));
        }
        AccountRequest::UseProfile(type_id) => {
            let item = find(type_id, &profile_kinds)?;
            store.equip_item(player, 0, item, catalog)?;
            messages.push(
                economy_messages::encode_profile_item(player.get() as u64, type_id, item.kind)
                    .expect("profile category has original response"),
            );
            return Ok(Some(messages));
        }
        AccountRequest::UnlockProfile(type_id) => vec![find(type_id, &profile_kinds)?],
        AccountRequest::UnlockPainting(type_id) => vec![find(type_id, &[ItemKind::Paint])?],
        AccountRequest::UnlockColors(ids) => ids
            .into_iter()
            .map(|id| find(id, &[ItemKind::PaintColor]))
            .collect::<Result<Vec<_>, _>>()?,
        AccountRequest::BuyBlock(type_id) => {
            let item = find(type_id, &[ItemKind::Module])?;
            if !inventory.owns(catalog, item) {
                return Err(PlayerStoreError::ItemNotOwned);
            }
            messages.push(economy_messages::encode_block_buy_success(type_id));
            vec![item]
        }
        AccountRequest::BuyShop {
            shop_type,
            item_ids,
        } => {
            let items = item_ids
                .iter()
                .map(|id| {
                    find(
                        *id,
                        &[
                            ItemKind::Skin,
                            ItemKind::Avatar,
                            ItemKind::AvatarFrame,
                            ItemKind::Sticker,
                            ItemKind::Paint,
                            ItemKind::PaintColor,
                            ItemKind::ChatFrame,
                            ItemKind::BackgroundWall,
                            ItemKind::CombatEmoji,
                        ],
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            messages.push(economy_messages::encode_shop_buy_success(
                shop_type, &item_ids,
            )?);
            items
        }
    };
    for item in &items {
        if !inventory.owns(catalog, *item) {
            return Err(PlayerStoreError::ItemNotOwned);
        }
    }
    let records = store.inventory_records(player, catalog)?;
    for page in [4, 7, 13, 20, 21] {
        let records: Vec<_> = records
            .iter()
            .filter(|(item_page, record)| {
                *item_page == page && items.iter().any(|item| item.type_id == record.type_id)
            })
            .map(|(_, record)| *record)
            .collect();
        if !records.is_empty() {
            messages.push(economy_messages::encode_inventory_add(page, &records)?);
        }
    }
    let cash = store
        .currency_account(player, Currency::StarCoins)?
        .wire_balance()
        .map_err(|_| PlayerStoreError::InvalidBalance)?;
    let gem = store
        .currency_account(player, Currency::RawStones)?
        .wire_balance()
        .map_err(|_| PlayerStoreError::InvalidBalance)?;
    messages.push(economy_messages::encode_cash_sync(cash, gem, 0, 0)?);
    Ok(Some(messages))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Currency {
    StarCoins,
    RawStones,
}

impl Currency {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StarCoins => "star_coins",
            Self::RawStones => "raw_stones",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CurrencyAccount {
    pub balance: u64,
    pub unlimited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsufficientFunds;

impl CurrencyAccount {
    /// The original UI accepts only signed 32-bit cash fields. Unlimited is a
    /// server policy; this display ceiling lets its local purchase checks pass.
    pub fn wire_balance(self) -> Result<i32, std::num::TryFromIntError> {
        if self.unlimited {
            Ok(i32::MAX)
        } else {
            i32::try_from(self.balance)
        }
    }

    pub fn spend(&mut self, amount: u64) -> Result<(), InsufficientFunds> {
        if self.unlimited {
            return Ok(());
        }
        self.balance = self.balance.checked_sub(amount).ok_or(InsufficientFunds)?;
        Ok(())
    }
}


