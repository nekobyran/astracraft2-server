//! Account inventory snapshots shared by ownership, equipment and purchases.

use crate::catalog::{Catalog, CatalogItem, ItemKind};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountInventory {
    pub all_catalog: bool,
    pub owned: Vec<CatalogItem>,
    pub equipped: Vec<(u32, CatalogItem)>,
}

impl AccountInventory {
    pub fn validate_blueprint_ownership(
        &self,
        catalog: &Catalog,
        blueprint: &crate::trial_messages::BlueprintData,
    ) -> Result<(), CatalogItem> {
        let modules = blueprint.plan.iter().map(|block| CatalogItem {
            kind: ItemKind::Module,
            type_id: block.block_type,
        });
        let paints = blueprint
            .painting_plans
            .iter()
            .filter(|paint| paint.type_id != 0)
            .map(|paint| CatalogItem {
                kind: ItemKind::Paint,
                type_id: paint.type_id,
            });
        let colors = blueprint
            .painting_plans
            .iter()
            .flat_map(|paint| paint.colors.iter())
            .filter(|color| **color != 0)
            .map(|color| CatalogItem {
                kind: ItemKind::PaintColor,
                type_id: *color,
            });
        let decals = blueprint
            .decal_plans
            .iter()
            .filter(|decal| decal.type_id != 0)
            .map(|decal| CatalogItem {
                kind: ItemKind::Sticker,
                type_id: decal.type_id,
            });
        let skins = blueprint
            .skin_plans
            .iter()
            .filter(|skin| skin.skin_type != 0)
            .map(|skin| CatalogItem {
                kind: ItemKind::Skin,
                type_id: skin.skin_type,
            });
        for item in modules
            .chain(paints)
            .chain(colors)
            .chain(decals)
            .chain(skins)
        {
            if !catalog.is_builtin(item) && !self.owns(catalog, item) {
                return Err(item);
            }
        }
        Ok(())
    }

    pub fn owns(&self, catalog: &Catalog, item: CatalogItem) -> bool {
        catalog.contains(item.kind, item.type_id)
            && (self.all_catalog || self.owned.contains(&item))
    }

    pub fn items(&self, catalog: &Catalog) -> Vec<CatalogItem> {
        catalog
            .items()
            .iter()
            .copied()
            .filter(|item| self.all_catalog || self.owned.contains(item))
            .collect()
    }
}


