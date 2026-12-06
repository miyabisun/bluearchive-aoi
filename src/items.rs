//! The item list: SchaleDB's items and the few it lacks (`data/extra`, icons
//! cut from screenshots), consumables first, the time-limited event items left
//! out.

use std::sync::Arc;

use serde::Deserialize;

use crate::{
    DataSource, Item,
    catalog::{Catalog, ListKey, Rules},
    icon::{IconBank, IconLoader, Mask},
    json_source, picture_source,
    shop::{self, Goods},
};

/// Whether the user keeps track of an item. On 2026-10-11 they dropped, from the
/// event point (P) on, the time-limited event items (gone with their event and
/// looked up on the event page) and the Valentine chocolates (they pile up for
/// every student within a few years). Consumables in that id range stay.
fn tracked(item: &Item) -> bool {
    item.category == "Consumable" || !(80_000..190_000).contains(&item.id)
}

/// Categories in the order the default list shows them; within a category
/// items ascend by id. Categories not listed come last.
const CATEGORY_ORDER: &[&str] = &["Consumable"];

fn key(item: &Item) -> ListKey {
    let rank = CATEGORY_ORDER
        .iter()
        .position(|c| *c == item.category)
        .unwrap_or(CATEGORY_ORDER.len());
    (rank, item.id)
}

pub const RULES: Rules = Rules {
    tracked,
    key,
    shown: key,
    // The "xN" count covers the bottom right of the icon.
    mask: Mask {
        left: 0.25,
        top: 0.8,
    },
};

/// A currency of the SchaleDB snapshot (`data/schaledb/currency.json`).
#[derive(Deserialize)]
struct Currency {
    id: i64,
    name: String,
    icon: String,
}

/// Builds the item catalog and shop goods together, sharing one `IconBank` across both
/// masks (`RULES.mask` and `shop::SLOT_MASK`) so every item icon is decoded once in parallel.
pub(crate) fn catalog_and_goods(
    source: &DataSource,
    sold: impl Fn(&str) -> bool,
) -> Result<(Catalog, Vec<Item>, Goods), String> {
    let mut items: Vec<Item> = json_source(source, "schaledb/items.json")?;
    let extras: Vec<Item> = json_source(source, "extra/items.json")?;
    if let Some(both) = extras.iter().find(|e| items.iter().any(|i| i.id == e.id)) {
        return Err(format!(
            "SchaleDB now has id {} ({}); remove it from data/extra",
            both.id, both.name
        ));
    }
    let extra_icons: Vec<String> = extras.iter().map(|e| e.icon.clone()).collect();
    items.extend(extras);

    let mut item_icons: Vec<String> = items.iter().map(|e| e.icon.clone()).collect();
    item_icons.sort_unstable();
    item_icons.dedup();
    let item_icon_count = item_icons.len();

    let mut shop_goods = items.clone();
    let equipment: Vec<Item> = json_source::<Vec<Item>>(source, "schaledb/equipment.json")?
        .into_iter()
        .filter(|e| sold(&e.name))
        .map(|e| Item {
            id: shop::EQUIPMENT_GOODS + e.id,
            ..e
        })
        .collect();
    let equipment_icons: Vec<String> = equipment.iter().map(|e| e.icon.clone()).collect();
    shop_goods.extend(equipment);
    shop_goods.extend(
        json_source::<Vec<Currency>>(source, "schaledb/currency.json")?
            .into_iter()
            .filter(|c| sold(&c.name))
            .map(|c| Item {
                id: shop::CURRENCY_GOODS + c.id,
                name: c.name,
                icon: c.icon,
                category: "Currency".to_owned(),
                tier: 0,
                rarity: None,
            }),
    );

    // Put item icons first (`0..item_icon_count`), followed by any extra shop-only icons.
    let mut extra_shop_icons: Vec<String> = shop_goods
        .iter()
        .map(|g| g.icon.clone())
        .filter(|name| item_icons.binary_search(name).is_err())
        .collect();
    extra_shop_icons.sort_unstable();
    extra_shop_icons.dedup();

    let mut all_icons = item_icons;
    all_icons.extend(extra_shop_icons);

    let icon_paths: Arc<Vec<String>> = Arc::new(
        all_icons
            .iter()
            .map(|name| {
                if equipment_icons.iter().any(|e| e == name) {
                    format!("schaledb/equipment-icons/{name}.webp")
                } else if extra_icons.iter().any(|e| e == name) {
                    format!("extra/icons/{name}.png")
                } else {
                    format!("schaledb/icons/{name}.webp")
                }
            })
            .collect(),
    );

    let loader_source = source.clone();
    let loader_paths = Arc::clone(&icon_paths);
    let loader: IconLoader =
        Arc::new(move |idx: usize| picture_source(&loader_source, &loader_paths[idx]));

    let bank = IconBank::build_streaming(all_icons.len(), &[RULES.mask, shop::SLOT_MASK], loader)?;
    let all_refs: Vec<&str> = all_icons.iter().map(String::as_str).collect();
    let item_refs = &all_refs[..item_icon_count];

    let catalog = Catalog::from_shared(items, RULES, item_refs, Arc::clone(&bank), 0);
    let goods = Goods::from_shared(&shop_goods, &all_refs, bank, 1);
    Ok((catalog, shop_goods, goods))
}
