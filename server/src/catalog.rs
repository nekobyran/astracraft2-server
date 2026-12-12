//! Server inventory catalog. IDs must come from recovered original data.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Local database categories, not native protocol discriminants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Module,
    Skin,
    Avatar,
    Sticker,
    Paint,
    PaintColor,
    AvatarFrame,
    ChatFrame,
    BackgroundWall,
    CombatEmoji,
    /// PAGE_NORM (categories 4/14/16): currency bundles and normal items.
    NormalItem,
    /// PAGE_FUNCTIONAL_ITEM (category 13).
    FunctionalItem,
    /// PAGE_BLOCK (category 15): the editor's placeable block set.
    BlockItem,
    /// PAGE_COUPON (category 17).
    Coupon,
    /// PAGE_ACTIVITY_ITEM (category 20).
    ActivityItem,
    /// PAGE_TRUMPET_SOUND (categories 19/21).
    TrumpetItem,
    /// PAGE_GIFT_ITEM (category 23).
    GiftItem,
    /// PAGE_SPECIAL_ITEM (category 24).
    SpecialItem,
    /// PAGE_TREASURE_BOX_ITEM (category 25).
    TreasureItem,
    /// PAGE_TITLE (category 26).
    Title,
    /// PAGE_INTIMACY_ITEM (category 27).
    IntimacyItem,
    /// PAGE_BUFF_CARD_ITEM (category 28).
    BuffCard,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Skin => "skin",
            Self::Avatar => "avatar",
            Self::Sticker => "sticker",
            Self::Paint => "paint",
            Self::PaintColor => "paint_color",
            Self::AvatarFrame => "avatar_frame",
            Self::ChatFrame => "chat_frame",
            Self::BackgroundWall => "background_wall",
            Self::CombatEmoji => "combat_emoji",
            Self::NormalItem => "normal_item",
            Self::FunctionalItem => "functional_item",
            Self::BlockItem => "block_item",
            Self::Coupon => "coupon",
            Self::ActivityItem => "activity_item",
            Self::TrumpetItem => "trumpet_item",
            Self::GiftItem => "gift_item",
            Self::SpecialItem => "special_item",
            Self::TreasureItem => "treasure_item",
            Self::Title => "title",
            Self::IntimacyItem => "intimacy_item",
            Self::BuffCard => "buff_card",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "module" => Some(Self::Module),
            "skin" => Some(Self::Skin),
            "avatar" => Some(Self::Avatar),
            "sticker" => Some(Self::Sticker),
            "paint" => Some(Self::Paint),
            "paint_color" => Some(Self::PaintColor),
            "avatar_frame" => Some(Self::AvatarFrame),
            "chat_frame" => Some(Self::ChatFrame),
            "background_wall" => Some(Self::BackgroundWall),
            "combat_emoji" => Some(Self::CombatEmoji),
            "normal_item" => Some(Self::NormalItem),
            "functional_item" => Some(Self::FunctionalItem),
            "block_item" => Some(Self::BlockItem),
            "coupon" => Some(Self::Coupon),
            "activity_item" => Some(Self::ActivityItem),
            "trumpet_item" => Some(Self::TrumpetItem),
            "gift_item" => Some(Self::GiftItem),
            "special_item" => Some(Self::SpecialItem),
            "treasure_item" => Some(Self::TreasureItem),
            "title" => Some(Self::Title),
            "intimacy_item" => Some(Self::IntimacyItem),
            "buff_card" => Some(Self::BuffCard),
            _ => None,
        }
    }
}

impl ItemKind {
    pub fn inventory_page(self) -> Option<u32> {
        match self {
            Self::Module => None,
            Self::Skin | Self::Sticker | Self::Paint | Self::PaintColor => Some(7),
            Self::Avatar | Self::AvatarFrame => Some(4),
            Self::ChatFrame => Some(13),
            Self::BackgroundWall => Some(20),
            Self::CombatEmoji => Some(21),
            Self::NormalItem => Some(1),
            Self::FunctionalItem => Some(8),
            Self::BlockItem => Some(9),
            Self::Coupon => Some(10),
            Self::ActivityItem => Some(11),
            Self::TrumpetItem => Some(12),
            Self::GiftItem => Some(14),
            Self::SpecialItem => Some(15),
            Self::TreasureItem => Some(16),
            Self::Title => Some(17),
            Self::IntimacyItem => Some(18),
            Self::BuffCard => Some(19),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CatalogItem {
    pub kind: ItemKind,
    pub type_id: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    items: BTreeSet<CatalogItem>,
    themes: Vec<String>,
    builtin: BTreeSet<CatalogItem>,
}

impl Catalog {
    pub fn new(items: impl IntoIterator<Item = CatalogItem>) -> Self {
        Self {
            items: items.into_iter().collect(),
            themes: Vec::new(),
            builtin: BTreeSet::new(),
        }
    }
    pub fn contains(&self, kind: ItemKind, type_id: u32) -> bool {
        self.items.contains(&CatalogItem { kind, type_id })
    }
    pub fn items(&self) -> &BTreeSet<CatalogItem> {
        &self.items
    }

    pub fn themes(&self) -> &[String] {
        &self.themes
    }

    pub fn is_builtin(&self, item: CatalogItem) -> bool {
        self.builtin.contains(&item)
    }
    /// Reads the static-only extraction contract, never the game's bytecode.
    pub fn from_recovered_contract(input: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct RecoveredCatalog {
            blocks: Vec<u32>,
            #[serde(rename = "themeFamilies")]
            theme_families: Vec<String>,
            defaults: RecoveredDefaults,
        }
        #[derive(Deserialize)]
        struct RecoveredDefaults {
            #[serde(rename = "DEFAULT_UNIQUE_ITEMS")]
            unique_items: Vec<u32>,
            #[serde(rename = "paintingDefaultSkin")]
            default_paint: u32,
        }
        #[derive(Deserialize)]
        struct Category {
            category: u32,
            ids: Vec<u32>,
        }
        #[derive(Deserialize)]
        struct Contract {
            catalog: RecoveredCatalog,
            categories: Vec<Category>,
        }
        let contract: Contract = serde_json::from_slice(input)?;
        let mut items: Vec<_> = contract
            .catalog
            .blocks
            .into_iter()
            .map(|type_id| CatalogItem {
                kind: ItemKind::Module,
                type_id,
            })
            .collect();
        for category in contract.categories {
            let kind = match category.category {
                4 | 14 | 16 => ItemKind::NormalItem,
                6 => ItemKind::Skin,
                7 => ItemKind::Avatar,
                8 => ItemKind::AvatarFrame,
                9 => ItemKind::Sticker,
                10 => ItemKind::Paint,
                11 => ItemKind::PaintColor,
                13 => ItemKind::FunctionalItem,
                15 => ItemKind::BlockItem,
                17 => ItemKind::Coupon,
                19 | 21 => ItemKind::TrumpetItem,
                20 => ItemKind::ActivityItem,
                22 => ItemKind::ChatFrame,
                23 => ItemKind::GiftItem,
                24 => ItemKind::SpecialItem,
                25 => ItemKind::TreasureItem,
                26 => ItemKind::Title,
                27 => ItemKind::IntimacyItem,
                28 => ItemKind::BuffCard,
                29 => ItemKind::BackgroundWall,
                30 => ItemKind::CombatEmoji,
                _ => continue,
            };
            items.extend(
                category
                    .ids
                    .into_iter()
                    .map(|type_id| CatalogItem { kind, type_id }),
            );
        }
        let mut result = Self::new(items);
        result.themes = contract.catalog.theme_families;
        result.builtin.insert(CatalogItem {
            kind: ItemKind::Paint,
            type_id: contract.catalog.defaults.default_paint,
        });
        for type_id in contract.catalog.defaults.unique_items {
            for kind in [ItemKind::Paint, ItemKind::PaintColor] {
                if result.contains(kind, type_id) {
                    result.builtin.insert(CatalogItem { kind, type_id });
                }
            }
        }
        Ok(result)
    }
}


