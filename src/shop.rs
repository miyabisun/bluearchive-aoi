//! The shop screen: which shop the menu has chosen and, card by card, what it
//! offers (told by its icon), the coin it is paid with and how many more times
//! it can be bought. What each costs is the shops' terms (`price`).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
};

use image::{RgbImage, RgbaImage, imageops};
use serde::{Deserialize, Serialize};

use crate::{
    Item, catalog,
    credit::DARK_DIGITS,
    glyph::{
        self, Ground, Style,
        bank::Bank,
        word::{self, Ink},
    },
    grid::Card,
    icon::{IconBank, IconMatcher, Mask, Rarity},
    price::{Price, Prices},
    quantity::Count,
    screen::{self, Anchor},
    strip::{NumberKind, StripBank, shop_held_roi, shop_price_roi},
    student::Area,
    tally::CONFIRM,
};

/// The shops whose offers are kept, as the menu names them (the user's choice
/// of 2026-10-12; 青輝石, カケラ(その他) and 戦術対抗戦 are left out).
pub const SHOPS: [&str; 6] = [
    "総力戦",
    "大決戦",
    "カケラ(文字)",
    "合同火力演習",
    "指名手配",
    "熟達証書",
];

/// Screen name reported by `title::read` / `shop::told` for the normal items shop.
pub const NORMAL_SCREEN: &str = "ショップ: 通常アイテム";
/// Screen name reported by `title::read` / `shop::told` for the Tactical Challenge shop
/// (overlay-only: student eleph badges without recording shelves).
pub const ARENA_SCREEN: &str = "ショップ: 戦術対抗戦";

/// The shops told by the menu's choice alone, for where the game is (see
/// `title`): their offers are not kept, and their cards show no bar to read
/// them by. Each as the menu names it and the screen it is; their words follow
/// `SHOPS`' among the bank's shops (ids from `SHOPS.len()`).
pub const TOLD: [(&str, &str); 2] = [
    ("通常アイテム", NORMAL_SCREEN),
    ("戦術対抗戦", ARENA_SCREEN),
];

/// Where the parts of the screen lie, in units (window heights at 16:9, see
/// `screen::unit`; measured on 2026-10-12 at 2222x1250 over the six shops).
/// Rows count from the top, but for the ends of the menu and of the cards'
/// view, which keep to the bottom (see `rows`). The menu down the left, its
/// chosen entry painted navy, the entry's name right of its icon and short of
/// the entry's slanting end (read up to either end, see `Goods::read`):
const MENU_START: f32 = 0.072;
const MENU_ENDS: [f32; 2] = [0.275, 0.30];
const MENU_ROWS: Span = (0.13, 0.80);
/// The cards scroll right of this (from the right edge), between these rows.
const PANEL: f32 = 0.92;
const VIEW: Span = (0.172, 0.84);
/// Each card's navy bar ("あとN回購入可能") spans between `BAR_WIDTH` and
/// `BAR_WIDEST` units across and `BAR_SHORTEST` to `BAR_TALLEST` units down.
const BAR_WIDTH: f32 = 0.16;
const BAR_WIDEST: f32 = 0.23;
const BAR_SHORTEST: f32 = 0.012;
const BAR_TALLEST: f32 = 0.032;
/// Typical width of one card's bar and the gap between adjacent cards' bars,
/// used to split a solid border row when adjacent bought-up cards touch.
const BAR_CARD_SPAN: f32 = 0.194;
const BAR_CARD_GAP: f32 = 0.015;
/// Bar-less shop cards (e.g. `戦術対抗戦`) omit the navy `"あとN回購入可能"` bar but share the
/// exact card geometry and carry a navy price strip inside each cyan purchase button. Measured
/// on `tests/fixtures/titles/shop-senjutsu.png` (`2370x1333`): price strips span `0.116..0.121`
/// units wide and `0.030` units tall, `0.058` right of the card's left edge, `0.017` left of its
/// right edge, and `0.0365` below where a regular card's bar top sits.
const PRICE_BAR_MIN_WIDTH: f32 = 0.095;
const PRICE_BAR_MAX_WIDTH: f32 = 0.145;
const PRICE_BAR_SHORTEST: f32 = 0.018;
const PRICE_BAR_TALLEST: f32 = 0.042;
const PRICE_BAR_BRIDGE: f32 = 0.025;
const PRICE_BAR_TO_CARD_LEFT: f32 = 0.058;
const PRICE_BAR_TO_CARD_RIGHT: f32 = 0.017;
const PRICE_BAR_TO_BAR_TOP: f32 = 0.0365;
const PRICE_BAR_VIRTUAL_BAR_H: f32 = 0.021;
/// The card's name, from the bar's top.
const NAME: Span = (-0.215, -0.145);
/// The price under the bar, from its bottom, and its coin's icon and its
/// digits from the card's left and right ends.
const PRICE: Span = (0.012, 0.048);
const COIN: Span = (0.02, 0.065);
const DIGITS: Span = (0.085, -0.045);
/// The clickable cyan purchase button below a card's bar (wrapping both the price strip and the
/// "購入" label), measured in screen units relative to the bar on `souryokusen-2-eval.png`.
const BUY_INSET_X: f32 = 0.008;
const BUY_TOP: f32 = 0.009;
const BUY_BOTTOM: f32 = 0.092;
/// Bottom clip of the shop card scroll viewport in screen units from `Anchor::Bottom` origin
/// (measured on unmasked 4:3 `1280x960` shop captures: cyan purchase buttons clip at `0.842`,
/// inside the outer grey shop panel ending at `0.853` above the `"初期化まで"` footer at `0.870`).
const BUY_VIEW_BOTTOM: f32 = 0.842;
/// The shop's coins over the cards: the centres of their icons from the right
/// edge, left one first (a shop with one coin shows only the right one). In a
/// shop with two, a card's coin is told by its icon's colour.
const COINS: [f32; 2] = [0.829, 0.552];
const COINS_ROW: f32 = 0.12;
const COIN_SIZE: f32 = 0.04;
/// How many of each coin are held, written right of its icon: from the icon's
/// centre, and the rows around `COINS_ROW` (measured on 2026-10-13: "530"
/// spans 0.031 to 0.09 right of its icon, the box ends 0.22 right of it).
const HELD: Span = (0.03, 0.2);
const HELD_ROWS: f32 = 0.025;
/// The icon slot over the bar, drawn like a card of the item list: its centre
/// from the bar's top and its height (fitted on 26 cards whose names read).
const SLOT_CENTRE: f32 = -0.0575;
const SLOT_HEIGHT: f32 = 0.13;
/// The bar covers the slot's bottom, the "xN" count with it.
pub(crate) const SLOT_MASK: Mask = Mask {
    left: 0.0,
    top: 0.8,
};
/// The bar's navy on a card still on sale. A card bought up is darkened
/// whole, its bar to about two thirds of this.
const BAR: [f32; 3] = [40.0, 64.0, 88.0];
const DARKENED: f32 = 0.85;
/// The chosen menu entry's letters are lighter than this on the navy.
const LIGHT: u8 = 160;
/// The farthest a part of the chosen menu entry may lie from the shop's name
/// as the tuning fixtures draw it (see `glyph::word`). Measured on 2026-10-14
/// over the shop fixtures: an entry lies within 4 of its own shop's name in a
/// window (a capture the names were not cut from), within 15 on a phone,
/// scaled up to the references (see `screen::normalize`), and 54 or farther
/// from any other's. On 2026-11-06, the titles' 通常アイテム fixture (see
/// `TOLD`) drawn from 1500 to 2370 wide by 10: within 16.2 of its own, 59 or
/// farther from any other's, and every shops fixture so drawn 62 or farther
/// from it.
const MENU_WORST: f32 = 24.0;
/// Parts of the menu's letters smaller than this share of the window height
/// squared are specks.
const SPECK: f32 = 6.0 / (1250.0 * 1250.0);
/// The light letters of a card's bar ("あと6回購入可能"), on a bar brightened
/// back first when its card is bought up. Only their lightest pixels: with
/// their soft edges the small digits touch ("57" one part; measured on
/// 2026-10-14, above 150 a few touched, above 190 none).
pub const BAR_STYLE: Style = Style {
    ink: |c| luminance(c) > 190,
    tall: 0.5,
    framed: false,
    ground: Ground::Free,
    widest: 1.3,
    width: 1.2,
    skew: 0.0,
    entire: false,
    within: None,
    line: false,
};
/// The white digits of a card's price ("1,800") on the navy, apart from the
/// light blue around; the comma is too short to count.
pub const PRICE_STYLE: Style = Style {
    ink: |c| c.iter().all(|&v| v > 200),
    tall: 0.6,
    framed: false,
    ground: Ground::Free,
    widest: 1.3,
    width: 1.2,
    skew: 0.0,
    entire: false,
    within: None,
    line: false,
};

type Span = (f32, f32);

/// An offer as read: the item, which of the shop's coins pays for it (0 the
/// left or only one, 1 the right) and how many more times it can be bought.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub id: i64,
    pub coin: u8,
    pub left: u32,
    /// The price on the card, read where the shop's terms leave it to the card.
    #[serde(default)]
    pub price: Option<u32>,
}

/// A currently visible shop card with its matched offer identity, remaining count, whether it is
/// a student's eleph (`SecretStone`), icon slot rectangle above the bar, and clickable purchase
/// button area in 1920x1080 reference coordinates (`Anchor::Top`).
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleCard {
    pub id: i64,
    pub coin: String,
    pub left: u32,
    pub eleph: bool,
    pub icon_area: crate::guide::Area,
    pub buy_area: crate::guide::Area,
}

/// What a frame of the shop screen shows: the shop, its offers, how many
/// of each of its coins are held (left one first; `None` not read), and the
/// currently visible cards with their purchase button rectangles.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub shop: &'static str,
    pub offers: Vec<Offer>,
    pub held: Vec<Option<u64>>,
    pub cards: Vec<VisibleCard>,
}

/// Where the shop screen is read besides its cards (`card_area`): the menu and
/// the coins over the cards with their counts. A fixture keeps these alone.
pub fn areas() -> Vec<Area> {
    let coins = COIN_SIZE / 2.0;
    // The menu's end keeps to the bottom (see `rows`): on a screen taller
    // than 16:9 it lies below where its start's edge puts it.
    let menu = |anchor| Area {
        from_right: false,
        x: (0.0, MENU_ENDS[1]),
        y: MENU_ROWS,
        anchor,
    };
    vec![
        menu(Anchor::Top),
        menu(Anchor::Bottom),
        Area {
            from_right: true,
            x: (COINS[0] + coins, COINS[1] - HELD.1),
            y: (COINS_ROW - HELD_ROWS, COINS_ROW + HELD_ROWS),
            anchor: Anchor::Top,
        },
    ]
}

/// Areas kept by `mask_fixture` for an overlay-only bar-less shop (such as `戦術対抗戦`):
/// the left menu, top coin bar, and right card panel.
pub fn arena_panel_areas() -> Vec<Area> {
    let mut all = areas();
    all.push(Area {
        from_right: true,
        x: (PANEL, 0.0),
        y: VIEW,
        anchor: Anchor::Top,
    });
    all.push(Area {
        from_right: true,
        x: (PANEL, 0.0),
        y: VIEW,
        anchor: Anchor::Bottom,
    });
    all
}
/// The unit the screen is drawn at (see `screen::unit`).
fn unit(image: &RgbImage) -> f32 {
    screen::unit(image.width(), image.height())
}

/// The rows `span` covers, its start kept to the top and its end to the bottom.
fn rows(image: &RgbImage, span: Span) -> (f32, f32) {
    let unit = unit(image);
    (
        span.0 * unit,
        Anchor::Bottom.origin(image.height(), unit) + span.1 * unit,
    )
}

/// The digits of how many are held of the coin whose icon is centred `at`
/// units from the right edge.
pub fn held_shapes(image: &RgbImage, at: f32) -> Option<Vec<Vec<f32>>> {
    let (w, u) = (image.width() as f32, unit(image));
    let x = w - at * u;
    let rect = (
        x + HELD.0 * u,
        (COINS_ROW - HELD_ROWS) * u,
        x + HELD.1 * u,
        (COINS_ROW + HELD_ROWS) * u,
    );
    let inside = rect.0 >= 0.0 && rect.2 <= w && rect.0 < rect.2;
    inside.then(|| {
        let rect = (rect.0 as u32, rect.1 as u32, rect.2 as u32, rect.3 as u32);
        glyph::shapes(image, rect, DARK_DIGITS)
    })
}

/// How many are held of the coin whose icon is centred `at` units from the
/// right edge, read in continuous grayscale.
fn held(image: &RgbImage, strips: &StripBank, at: f32) -> Option<u64> {
    let u = unit(image);
    let (rect, cap_h) = shop_held_roi(image.width(), u, at)?;
    strips.read_formatted_number(image, rect, cap_h, NumberKind::ShopHeld)
}

/// Where the shop's coins are shown, from the right edge (see `COINS`), for a
/// shop of `coins` coins.
pub fn coins_at(coins: usize) -> &'static [f32] {
    &COINS[COINS.len() - coins.min(COINS.len())..]
}

/// The navy of the chosen menu entry and of the bars, and the darker navy of
/// the bars of cards bought up.
#[inline]
fn navy(c: [u8; 3]) -> bool {
    let [r, g, b] = c;
    r < 60 && g < 85 && (40..110).contains(&b) && b > r + 25
}

/// What tells the goods of a shop apart: their icons, drawn as on the item
/// list's cards.
pub struct Goods {
    matcher: IconMatcher,
    /// The items each icon draws.
    drawn: Vec<Vec<i64>>,
    /// Hash of what the last frame was read from (see `read_from_hash`) and what it read:
    /// a still screen's stays the same to the pixel, and so does its reading.
    last: Mutex<Option<(u64, Option<Seen>)>>,
    /// Hash of the card panel for the last bar-less arena shop frame and its matched visible cards.
    last_arena: Mutex<Option<(u64, Vec<VisibleCard>)>>,
}

impl Goods {
    /// The goods among `items`, whose icons `picture` gives by name.
    pub fn new(
        items: &[Item],
        picture: impl Fn(&str) -> Result<RgbaImage, String>,
    ) -> Result<Self, String> {
        let mut icons: Vec<&str> = items.iter().map(|i| i.icon.as_str()).collect();
        icons.sort_unstable();
        icons.dedup();
        let pictures = icons
            .iter()
            .map(|name| picture(name))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            // A shop's icon slot is drawn as a card of the item list, its
            // colour the item's rarity.
            matcher: IconMatcher::new(&pictures, catalog::rarities(items, &icons), SLOT_MASK),
            drawn: icons
                .iter()
                .map(|name| {
                    items
                        .iter()
                        .filter(|i| i.icon == *name)
                        .map(|i| i.id)
                        .collect()
                })
                .collect(),
            last: Mutex::new(None),
            last_arena: Mutex::new(None),
        })
    }

    /// The goods among `items`, sharing `bank` under `mask_idx` over `icons`.
    pub(crate) fn from_shared(
        items: &[Item],
        icons: &[&str],
        bank: Arc<IconBank>,
        mask_idx: usize,
    ) -> Self {
        Self {
            matcher: IconMatcher::from_shared(
                bank,
                mask_idx,
                icons.len(),
                catalog::rarities(items, icons),
            ),
            drawn: icons
                .iter()
                .map(|name| {
                    items
                        .iter()
                        .filter(|i| i.icon == *name)
                        .map(|i| i.id)
                        .collect()
                })
                .collect(),
            last: Mutex::new(None),
            last_arena: Mutex::new(None),
        }
    }

    /// Underlying icon matcher.
    pub(crate) fn matcher(&self) -> &IconMatcher {
        &self.matcher
    }

    /// Pre-uploads the shop goods icon templates to the GPU backend.
    pub fn warm_gpu(&self) -> bool {
        self.matcher.warm_gpu()
    }

    /// Reads the shop screen: the chosen shop, when it is one kept, and the
    /// offers of the cards shown whole; `prices` tell how many coins it takes,
    /// `glyphs` the shops' names, and `strips` the cards' bars, prices, and
    /// held coin counts. Any other screen gives `None`.
    /// A frame read from the same as the last one (see `read_from`) reads as
    /// it did.
    pub fn read(
        &self,
        image: &RgbImage,
        glyphs: &Bank,
        strips: &StripBank,
        prices: &Prices,
    ) -> Option<Seen> {
        self.read_with(image, || (glyphs, strips), prices)
    }

    /// Like `read`, resolving `(glyphs, strips)` lazily only after confirming the frame has a
    /// shop menu and offer bars so non-shop frames do not trigger glyph bank loading.
    pub(crate) fn read_with<'a>(
        &self,
        image: &RgbImage,
        refs: impl FnOnce() -> (&'a Bank, &'a StripBank),
        prices: &Prices,
    ) -> Option<Seen> {
        let entry = menu_entry(image)?;
        let bars = bars(image);
        if bars.is_empty() {
            return None;
        }
        let from = read_from_hash(image, entry);
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((seen_from, seen)) = last.as_ref()
            && *seen_from == from
        {
            return seen.clone();
        }
        let (glyphs, strips) = refs();
        let seen = self.read_afresh(image, (glyphs, strips), prices, entry, &bars);
        *last = Some((from, seen.clone()));
        seen
    }

    fn read_afresh(
        &self,
        image: &RgbImage,
        (glyphs, strips): (&Bank, &StripBank),
        prices: &Prices,
        entry: (u32, u32),
        bars: &[Bar],
    ) -> Option<Seen> {
        let ink = entry_ink(image, entry)?;
        let none = BTreeMap::new();
        let named = word::nearest(&ink, &glyphs.index.shops, &glyphs.tiles, &none, MENU_WORST)?;
        let shop = SHOPS.get(usize::try_from(named.id).ok()?).copied()?;
        let coins = if prices.coins(shop).len() > 1 {
            coin_colours(image)
        } else {
            Vec::new()
        };
        let prepped: Vec<_> = if bars.len() <= 2 {
            bars.iter()
                .filter_map(|bar| Self::prep_offer(image, strips, bar, &coins, (shop, prices)))
                .collect()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = bars
                    .iter()
                    .map(|bar| {
                        let coins = &coins;
                        scope.spawn(move || {
                            Self::prep_offer(image, strips, bar, coins, (shop, prices))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .filter_map(|h| h.join().expect("shop offer worker panicked"))
                    .collect()
            })
        };
        let looks: Vec<crate::icon::Look> = prepped.iter().map(|p| p.look.clone()).collect();
        let all: Vec<usize> = (0..self.drawn.len()).collect();
        let matched = self.matcher.identify_looks(&looks, &all);
        let coin_names = prices.coins(shop);
        let mut offers = Vec::new();
        let mut cards = Vec::new();
        for (p, icon) in prepped.into_iter().zip(matched) {
            let sold_at = |id| {
                p.shown.is_some()
                    && prices.find(shop, id, p.coin, None).map(|pr| pr.price) == p.shown
            };
            let Some(id) = decide(icon, &self.drawn, sold_at) else {
                continue;
            };
            offers.push(Offer {
                id,
                coin: p.coin,
                left: p.times,
                price: p.price,
            });
            if let (Some(coin_name), Some(icon_area), Some(buy_area)) =
                (coin_names.get(usize::from(p.coin)), p.icon_area, p.buy_area)
            {
                cards.push(VisibleCard {
                    id,
                    coin: coin_name.clone(),
                    left: p.times,
                    eleph: prices.is_kind(id, "神名文字"),
                    icon_area,
                    buy_area,
                });
            }
        }
        // A shop with one coin shows it where a shop with two shows the right one.
        let held = coins_at(coin_names.len())
            .iter()
            .map(|&at| held(image, strips, at))
            .collect();
        Some(Seen {
            shop,
            offers,
            held,
            cards,
        })
    }

    /// Reads the non-icon fields and prepares the icon `Look` for a single shop card.
    fn prep_offer(
        image: &RgbImage,
        strips: &StripBank,
        bar: &Bar,
        coins: &[[f32; 3]],
        (shop, prices): (&str, &Prices),
    ) -> Option<PreppedOffer> {
        let u = unit(image);
        let (left, _, _, _) = card_area(image, bar)?;
        let bottom = bar.bottom as f32;
        let times = strips.read_shop_bar(image, bar)?;
        let shown = || {
            let (rect, cap_h) = shop_price_roi(u, bar)?;
            strips
                .read_formatted_number(image, rect, cap_h, NumberKind::ShopPrice)
                .and_then(|v| u32::try_from(v).ok())
        };
        let price = if prices.reads_price(shop) {
            Some(shown()?)
        } else {
            None
        };
        let coin_at = (
            left + f32::midpoint(COIN.0, COIN.1) * u,
            bottom + f32::midpoint(PRICE.0, PRICE.1) * u,
        );
        let coin = if coins.is_empty() {
            0
        } else {
            nearest(&mean(image, coin_at.0, coin_at.1, COIN.1 - COIN.0)?, coins)?
        };
        let shown = price.or_else(shown);
        let look = Self::icon_look(image, bar)?;
        let icon_area = icon_area(image, bar);
        let buy_area = buy_area(image, bar);
        Some(PreppedOffer {
            times,
            price,
            shown,
            coin,
            look,
            icon_area,
            buy_area,
        })
    }

    /// Reads visible cards on a bar-less shop screen (`戦術対抗戦`) using each card's navy price
    /// strip to anchor its icon slot, identifying items by exact icon match without recording
    /// shelves or offers.
    pub fn read_arena_cards(&self, image: &RgbImage, prices: &Prices) -> Vec<VisibleCard> {
        let from = panel_hash(image);
        let mut last = self
            .last_arena
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((seen_from, cards)) = last.as_ref()
            && *seen_from == from
        {
            return cards.clone();
        }
        let pairs = price_bars(image);
        if pairs.is_empty() {
            *last = Some((from, Vec::new()));
            return Vec::new();
        }
        let mut prepped = Vec::with_capacity(pairs.len());
        for (price_bar, virtual_bar) in pairs {
            let dark = darkening(image, &price_bar);
            let Some(look) = Self::icon_look_with_darkening(image, &virtual_bar, dark) else {
                continue;
            };
            let (Some(icon_area), Some(buy_area)) = (
                icon_area(image, &virtual_bar),
                buy_area(image, &virtual_bar),
            ) else {
                continue;
            };
            prepped.push((look, icon_area, buy_area));
        }
        let looks: Vec<crate::icon::Look> = prepped.iter().map(|(l, _, _)| l.clone()).collect();
        let all: Vec<usize> = (0..self.drawn.len()).collect();
        let matched = self.matcher.identify_looks(&looks, &all);
        let mut cards = Vec::with_capacity(prepped.len());
        for ((_, icon_area, buy_area), icon) in prepped.into_iter().zip(matched) {
            let Some(id) = decide(icon, &self.drawn, |_| false) else {
                continue;
            };
            cards.push(VisibleCard {
                id,
                coin: String::new(),
                left: 1,
                eleph: prices.is_kind(id, "神名文字"),
                icon_area,
                buy_area,
            });
        }
        *last = Some((from, cards.clone()));
        cards
    }

    /// The resampled `Look` of the card over `bar`, brightened back first when it is bought up.
    fn icon_look(image: &RgbImage, bar: &Bar) -> Option<crate::icon::Look> {
        Self::icon_look_with_darkening(image, bar, darkening(image, bar))
    }

    /// The resampled `Look` of the card over `bar`, brightened using a pre-measured `darkening`
    /// factor (measured on `bar` itself for regular shops, or on the price strip for bar-less
    /// shops such as `戦術対抗戦`).
    fn icon_look_with_darkening(
        image: &RgbImage,
        bar: &Bar,
        darkening: f32,
    ) -> Option<crate::icon::Look> {
        let u = unit(image);
        let (cx, cy) = (
            (bar.left + bar.right) as f32 / 2.0,
            bar.top as f32 + SLOT_CENTRE * u,
        );
        // The slot with room for the matcher's position search.
        let reach = SLOT_HEIGHT * u;
        let mut around = crop(image, cx - reach, cy - reach, cx + reach, cy + reach)?;
        if darkening < DARKENED && darkening > 0.1 {
            for p in around.pixels_mut() {
                p.0 = p.0.map(|v| (f32::from(v) / darkening).min(255.0) as u8);
            }
        }
        let height = (SLOT_HEIGHT * u) as u32;
        let card = Card {
            left: reach - height as f32 / 2.0,
            width: height as f32,
            top: (reach - height as f32 / 2.0) as u32,
            height,
        };
        Some(IconMatcher::look(&around, &card, None))
    }
}

struct PreppedOffer {
    times: u32,
    price: Option<u32>,
    shown: Option<u32>,
    coin: u8,
    look: crate::icon::Look,
    icon_area: Option<crate::guide::Area>,
    buy_area: Option<crate::guide::Area>,
}

/// What the card over `bar` is read from, `(x0, y0, x1, y1)`: from its name to
/// its price, between the bar's ends. `None` where the viewport cuts it.
pub fn card_area(image: &RgbImage, bar: &Bar) -> Option<(f32, f32, f32, f32)> {
    let u = unit(image);
    let top = bar.top as f32 + NAME.0 * u;
    let bottom = bar.bottom as f32 + PRICE.1 * u;
    let (first, last) = rows(image, VIEW);
    (top >= first && bottom <= last).then_some((bar.left as f32, top, bar.right as f32, bottom))
}

/// The icon slot rectangle above `bar` spanning the card width, projected into 1920x1080
/// reference coordinates (`Anchor::Top`).
pub fn icon_area(image: &RgbImage, bar: &Bar) -> Option<crate::guide::Area> {
    let vp = crate::guide::Viewport::new(image.width(), image.height())?;
    let u = unit(image);
    let left = bar.left as f32;
    let right = bar.right as f32;
    let top = bar.top as f32 + (SLOT_CENTRE - SLOT_HEIGHT * 0.5) * u;
    let bottom = bar.top as f32;
    if right <= left || bottom <= top {
        return None;
    }
    let (x0, y0) = vp.unproject((left, top), Anchor::Top);
    let (x1, y1) = vp.unproject((right, bottom), Anchor::Top);
    Some((x0, y0, x1, y1))
}

/// The clickable purchase button rectangle below `bar` (price strip and "購入" label),
/// projected into 1920x1080 reference coordinates (`Anchor::Top`).
pub fn buy_area(image: &RgbImage, bar: &Bar) -> Option<crate::guide::Area> {
    let vp = crate::guide::Viewport::new(image.width(), image.height())?;
    let u = unit(image);
    let left = bar.left as f32 + BUY_INSET_X * u;
    let right = bar.right as f32 - BUY_INSET_X * u;
    let top = bar.bottom as f32 + BUY_TOP * u;
    let view_bottom = Anchor::Bottom.origin(image.height(), u) + BUY_VIEW_BOTTOM * u;
    let bottom = (bar.bottom as f32 + BUY_BOTTOM * u).min(view_bottom);
    if right <= left || bottom <= top {
        return None;
    }
    let (x0, y0) = vp.unproject((left, top), Anchor::Top);
    let (x1, y1) = vp.unproject((right, bottom), Anchor::Top);
    Some((x0, y0, x1, y1))
}

/// The letters of the chosen menu entry, when the menu shows one.
pub fn menu_ink(image: &RgbImage) -> Option<Ink> {
    entry_ink(image, menu_entry(image)?)
}

/// The screen of the shop the menu has chosen, among `TOLD`: its name nearer
/// to one of theirs than to any kept shop's.
pub fn told(image: &RgbImage, glyphs: &Bank) -> Option<&'static str> {
    let none = BTreeMap::new();
    let named = word::nearest(
        &menu_ink(image)?,
        &glyphs.index.shops,
        &glyphs.tiles,
        &none,
        MENU_WORST,
    )?;
    let told = usize::try_from(named.id).ok()?.checked_sub(SHOPS.len())?;
    TOLD.get(told).map(|&(_, screen)| screen)
}

/// The letters of the chosen menu entry, whose rows are `(top, bottom)`.
fn entry_ink(image: &RgbImage, (top, bottom): (u32, u32)) -> Option<Ink> {
    let u = unit(image);
    let (left, right) = ((MENU_START * u) as u32, (MENU_ENDS[1] * u) as u32);
    if right > image.width() {
        return None;
    }
    let least = (SPECK * u * u).round().max(1.0) as usize;
    Some(Ink::parts(
        image,
        (left, top, right, bottom + 1),
        |c| luminance(c) > LIGHT,
        least,
    ))
}

/// The letters of the bar of the card over `bar` ("あと6回購入可能"),
/// brightened back first when the card is bought up.
pub fn bar_shapes(image: &RgbImage, bar: &Bar) -> Vec<Vec<f32>> {
    let mut picture = imageops::crop_imm(
        image,
        bar.left,
        bar.top,
        bar.right - bar.left,
        bar.bottom - bar.top + 1,
    )
    .to_image();
    let darkening = darkening(image, bar);
    if darkening < DARKENED {
        for p in picture.pixels_mut() {
            p.0 = p.0.map(|v| (f32::from(v) / darkening).min(255.0) as u8);
        }
    }
    let (w, h) = picture.dimensions();
    glyph::shapes(&picture, (0, 0, w, h), BAR_STYLE)
}

/// The references of a bar's letters ("あと…回購入可能", in pieces) are kept
/// under this character among its digits'.
pub const BAR_LETTER: char = '#';

/// The digits of the price under the bar of the card over `bar`.
pub fn price_shapes(image: &RgbImage, bar: &Bar) -> Option<Vec<Vec<f32>>> {
    let u = unit(image);
    let (left, _, right, price_bottom) = card_area(image, bar)?;
    let rect = (
        left + DIGITS.0 * u,
        bar.bottom as f32 + PRICE.0 * u,
        right + DIGITS.1 * u,
        price_bottom,
    );
    (rect.0 < rect.2).then(|| {
        let rect = (rect.0 as u32, rect.1 as u32, rect.2 as u32, rect.3 as u32);
        glyph::shapes(image, rect, PRICE_STYLE)
    })
}

/// How much darker than on sale the bar is drawn (1: not at all).
fn darkening(image: &RgbImage, bar: &Bar) -> f32 {
    let navy_pixels: Vec<[u8; 3]> = (bar.top..=bar.bottom)
        .flat_map(|y| (bar.left..bar.right).map(move |x| image.get_pixel(x, y).0))
        .filter(|&c| navy(c))
        .collect();
    let n = navy_pixels.len().max(1) as f32;
    (0..3)
        .map(|c| navy_pixels.iter().map(|p| f32::from(p[c])).sum::<f32>() / n / BAR[c])
        .sum::<f32>()
        / 3.0
}

/// The rows `(top, bottom)` of the chosen menu entry.
fn menu_entry(image: &RgbImage) -> Option<(u32, u32)> {
    let u = unit(image);
    let x1 = ((MENU_ENDS[0] * u) as u32).min(image.width()) as usize;
    if x1 == 0 {
        return None;
    }
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let max_non_navy = x1 / 2;
    let (first, last) = rows(image, MENU_ROWS);
    let y_start = first as u32;
    let y_end = (last as u32).min(image.height());
    let row_is_navy = |y: u32| {
        let row = &raw[y as usize * stride..y as usize * stride + x1 * 3];
        let mut non_navy = 0usize;
        for &px in row.as_chunks::<3>().0 {
            if !navy(px) {
                non_navy += 1;
                if non_navy > max_non_navy {
                    return false;
                }
            }
        }
        true
    };
    // A valid entry spans 0.06..0.12 units (> 50 rows), so probing every 4th row
    // rejects non-shop screens without scanning every row.
    let (mut probe_first, mut probe_last) = (None, 0u32);
    for y in (y_start..y_end).step_by(4) {
        if row_is_navy(y) {
            if probe_first.is_none() {
                probe_first = Some(y);
            }
            probe_last = y;
        }
    }
    let first_hit = probe_first?;
    let mut top = first_hit;
    while top > y_start && row_is_navy(top - 1) {
        top -= 1;
    }
    let mut bottom = probe_last;
    while bottom + 1 < y_end && row_is_navy(bottom + 1) {
        bottom += 1;
    }
    // Check if there are any additional isolated navy rows outside the probe hits.
    if first_hit > y_start {
        let check_from = first_hit.saturating_sub(3).max(y_start);
        for y in check_from..top {
            if row_is_navy(y) {
                top = y;
                break;
            }
        }
    }
    if probe_last + 1 < y_end {
        let check_to = (probe_last + 4).min(y_end);
        for y in (bottom + 1..check_to).rev() {
            if row_is_navy(y) {
                bottom = y;
                break;
            }
        }
    }
    // A single entry, about a twelfth of a unit tall.
    ((0.06..0.12).contains(&((bottom - top) as f32 / u))).then_some((top, bottom))
}

/// Hash of the card panel pixels alone (used for bar-less arena shop caching).
fn panel_hash(image: &RgbImage) -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let w = image.width() as usize;
    let stride = w * 3;
    let u = unit(image);
    let from = w.saturating_sub((PANEL * u) as usize) * 3;
    let raw = image.as_raw();
    let view_end = (rows(image, VIEW).1 as usize).min(image.height() as usize);
    hasher.write_usize(w);
    hasher.write_usize(view_end);
    for y in 0..view_end {
        hasher.write(&raw[y * stride + from..(y + 1) * stride]);
    }
    hasher.finish()
}

/// Hash of what a shop is read from: the card panel with the coins over it, row by
/// row, then the chosen menu entry's rows and its letters (the pixels its name
/// is read from, see `entry_ink`), so a sparkle over the entry or its going
/// counts as another frame. The rest of the menu moves on a still screen.
fn read_from_hash(image: &RgbImage, (top, bottom): (u32, u32)) -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let w = image.width() as usize;
    let stride = w * 3;
    let u = unit(image);
    let from = w.saturating_sub((PANEL * u) as usize) * 3;
    let raw = image.as_raw();
    let view_end = (rows(image, VIEW).1 as usize).min(image.height() as usize);
    hasher.write_usize(w);
    hasher.write_usize(view_end);
    for y in 0..view_end {
        hasher.write(&raw[y * stride + from..(y + 1) * stride]);
    }
    hasher.write_u32(top);
    hasher.write_u32(bottom);
    let (left, right) = (
        (MENU_START * u) as usize,
        ((MENU_ENDS[1] * u) as usize).min(w),
    );
    for y in top..=bottom {
        let row = &raw[y as usize * stride + left * 3..y as usize * stride + right * 3];
        for &px in row.as_chunks::<3>().0 {
            hasher.write_u8(u8::from(luminance(px) > LIGHT));
        }
    }
    hasher.finish()
}

/// A card's bar: its left and right ends and its top and bottom rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// Splits a horizontal navy run `(left, right)` into single-card bar spans when
/// a darkened border row bridges 2 to 4 adjacent cards.
fn split_bar_run(left: u32, right: u32, u: f32, min_width: u32, max_width: u32) -> Vec<(u32, u32)> {
    let span = right - left;
    if span < min_width {
        return Vec::new();
    }
    if span <= max_width {
        return vec![(left, right)];
    }
    let card = BAR_CARD_SPAN * u;
    let gap = BAR_CARD_GAP * u;
    let count = ((span as f32 + gap) / (card + gap)).round();
    if !(2.0..=4.0).contains(&count) || (count * (card + gap) - gap - span as f32).abs() > 0.025 * u
    {
        return Vec::new();
    }
    let n = count as u32;
    let each = (span as f32 - (count - 1.0) * gap) / count;
    (0..n)
        .map(|i| {
            let l = left + (i as f32 * (each + gap)).round() as u32;
            let r = (l + each.round() as u32).min(right);
            (l, r)
        })
        .filter(|(l, r)| r - l >= min_width && r - l <= max_width)
        .collect()
}

/// The cards' bars, row by row. The white letters cut the navy, so a bar is
/// navy runs bridging short gaps, its rows joined across the letters.
pub fn bars(image: &RgbImage) -> Vec<Bar> {
    let (w, u) = (image.width(), unit(image));
    let from = w.saturating_sub((PANEL * u) as u32);
    let min_width = (BAR_WIDTH * u) as u32;
    let max_width = (BAR_WIDEST * u) as u32;
    let (first, last) = rows(image, VIEW);
    let raw = image.as_raw();
    let stride = w as usize * 3;
    let merge_gap = (0.02 * u) as u32;
    let bridge = ((0.0075 * u).round() as u32).clamp(5, 8);
    let mut out: Vec<Bar> = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for y in (first as u32)..(last as u32).min(image.height()) {
        runs.clear();
        let row = &raw[y as usize * stride + from as usize * 3..(y as usize + 1) * stride];
        for (i, &px) in row.as_chunks::<3>().0.iter().enumerate() {
            if navy(px) {
                let x = from + i as u32;
                match runs.last_mut() {
                    Some(run) if x - run.1 <= bridge => run.1 = x + 1,
                    _ => runs.push((x, x + 1)),
                }
            }
        }
        for &(raw_left, raw_right) in &runs {
            for (left, right) in split_bar_run(raw_left, raw_right, u, min_width, max_width) {
                match out.iter_mut().find(|b| {
                    b.bottom + merge_gap >= y
                        && b.right.min(right) > b.left.max(left) + min_width / 2
                        && right.max(b.right) - left.min(b.left) <= max_width
                }) {
                    Some(bar) => {
                        bar.bottom = y;
                        bar.left = bar.left.min(left);
                        bar.right = bar.right.max(right);
                    }
                    None => out.push(Bar {
                        left,
                        right,
                        top: y,
                        bottom: y,
                    }),
                }
            }
        }
    }
    finalize_navy_bars(
        out,
        image,
        (min_width, max_width),
        (BAR_SHORTEST * u, BAR_TALLEST * u),
        bridge,
    )
}

/// Expands raw navy bands vertically across letter rows, merges overlapping detections,
/// trims 1-to-3 px drop-shadow border leaks, and filters by `(min_width, max_width)` and
/// `(shortest, tallest)` pixel bounds.
fn finalize_navy_bars(
    mut out: Vec<Bar>,
    image: &RgbImage,
    (min_width, max_width): (u32, u32),
    (shortest, tallest): (f32, f32),
    trim_bridge: u32,
) -> Vec<Bar> {
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let h = image.height();
    let navy_share = |bar: &Bar, y: u32| {
        let slice = &raw[y as usize * stride + bar.left as usize * 3
            ..y as usize * stride + bar.right as usize * 3];
        let mut n = 0usize;
        for &px in slice.as_chunks::<3>().0 {
            if navy(px) {
                n += 1;
            }
        }
        n as f32 / (bar.right - bar.left) as f32
    };
    let short = |b: &Bar| ((b.bottom - b.top) as f32) < shortest;
    let tall = |b: &Bar| ((b.bottom - b.top) as f32) > tallest;
    for bar in &mut out {
        while bar.top > 0 && !tall(bar) && navy_share(bar, bar.top - 1) >= BAR_ROW {
            bar.top -= 1;
        }
        while bar.bottom + 1 < h && !tall(bar) && navy_share(bar, bar.bottom + 1) >= BAR_ROW {
            bar.bottom += 1;
        }
    }
    out.retain(|b| !short(b) && !tall(b));
    let mut deduped: Vec<Bar> = Vec::with_capacity(out.len());
    for bar in out {
        if let Some(prev) = deduped.iter_mut().find(|b| {
            b.bottom >= bar.top
                && bar.bottom >= b.top
                && b.right.min(bar.right) > b.left.max(bar.left) + min_width / 2
                && bar.right.max(b.right) - bar.left.min(b.left) <= max_width
        }) {
            prev.left = prev.left.min(bar.left);
            prev.right = prev.right.max(bar.right);
            prev.top = prev.top.min(bar.top);
            prev.bottom = prev.bottom.max(bar.bottom);
        } else {
            deduped.push(bar);
        }
    }
    for bar in &mut deduped {
        trim_bar_edges(bar, raw, stride, trim_bridge);
    }
    deduped.retain(|b| {
        !short(b) && !tall(b) && b.right - b.left >= min_width && b.right - b.left <= max_width
    });
    deduped
}

/// Detects navy price strips inside bar-less shop cards (such as `戦術対抗戦`) and returns
/// `(price_bar, virtual_bar)` pairs for every whole card inside `VIEW`, where `virtual_bar` sits
/// at the exact coordinates a regular shop's `"あとN回購入可能"` bar would occupy so `card_area`,
/// `icon_area`, `buy_area`, and `icon_look` reuse identical geometry.
pub fn price_bars(image: &RgbImage) -> Vec<(Bar, Bar)> {
    let (w, h, u) = (image.width(), image.height(), unit(image));
    let from = w.saturating_sub((PANEL * u) as u32);
    let min_width = (PRICE_BAR_MIN_WIDTH * u) as u32;
    let max_width = (PRICE_BAR_MAX_WIDTH * u) as u32;
    let (first, last) = rows(image, VIEW);
    let raw = image.as_raw();
    let stride = w as usize * 3;
    let merge_gap = (0.015 * u) as u32;
    let bridge = ((PRICE_BAR_BRIDGE * u).round() as u32).max(8);
    let mut out: Vec<Bar> = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for y in (first as u32)..(last as u32).min(h) {
        runs.clear();
        let row = &raw[y as usize * stride + from as usize * 3..(y as usize + 1) * stride];
        for (i, &px) in row.as_chunks::<3>().0.iter().enumerate() {
            if navy(px) {
                let x = from + i as u32;
                match runs.last_mut() {
                    Some(run) if x - run.1 <= bridge => run.1 = x + 1,
                    _ => runs.push((x, x + 1)),
                }
            }
        }
        for &(left, right) in &runs {
            let span = right - left;
            if span < min_width || span > max_width {
                continue;
            }
            match out.iter_mut().find(|b| {
                b.bottom + merge_gap >= y
                    && b.right.min(right) > b.left.max(left) + min_width / 2
                    && right.max(b.right) - left.min(b.left) <= max_width
            }) {
                Some(bar) => {
                    bar.bottom = y;
                    bar.left = bar.left.min(left);
                    bar.right = bar.right.max(right);
                }
                None => out.push(Bar {
                    left,
                    right,
                    top: y,
                    bottom: y,
                }),
            }
        }
    }
    let trim_bridge = ((0.0075 * u).round() as u32).clamp(5, 8);
    let deduped = finalize_navy_bars(
        out,
        image,
        (min_width, max_width),
        (PRICE_BAR_SHORTEST * u, PRICE_BAR_TALLEST * u),
        trim_bridge,
    );
    let dx_left = (PRICE_BAR_TO_CARD_LEFT * u).round() as u32;
    let dx_right = (PRICE_BAR_TO_CARD_RIGHT * u).round() as u32;
    let dy_top = (PRICE_BAR_TO_BAR_TOP * u).round() as u32;
    let bar_h = (PRICE_BAR_VIRTUAL_BAR_H * u).round() as u32;
    deduped
        .into_iter()
        .filter_map(|price_bar| {
            let top = price_bar.top.checked_sub(dy_top)?;
            let virtual_bar = Bar {
                left: price_bar.left.saturating_sub(dx_left),
                right: (price_bar.right + dx_right).min(w),
                top,
                bottom: (top + bar_h).min(h.saturating_sub(1)),
            };
            card_area(image, &virtual_bar).map(|_| (price_bar, virtual_bar))
        })
        .collect()
}

/// Trims 1-to-3 row border leaks and detached 1-px card drop-shadow borders bridged across the
/// 4..6 px white card frame inside the letter-free outer ~5% margin of `bar`.
fn trim_bar_edges(bar: &mut Bar, raw: &[u8], stride: usize, bridge: u32) {
    let h = (bar.bottom - bar.top + 1) as usize;
    let is_navy_col = |x: u32| {
        let count = (bar.top..=bar.bottom)
            .filter(|&y| {
                let i = y as usize * stride + x as usize * 3;
                navy([raw[i], raw[i + 1], raw[i + 2]])
            })
            .count();
        count * 5 >= h * 2
    };
    while bar.left < bar.right && !is_navy_col(bar.left) {
        bar.left += 1;
    }
    while bar.right > bar.left && !is_navy_col(bar.right - 1) {
        bar.right -= 1;
    }
    let margin = (bridge + 2).min((bar.right - bar.left) / 12);
    if let Some(gap) = (bar.left..bar.left + margin).rfind(|&x| !is_navy_col(x)) {
        bar.left = gap + 1;
    }
    if let Some(gap) = (bar.right - margin..bar.right).find(|&x| !is_navy_col(x)) {
        bar.right = gap;
    }
}

/// A row of a bar's letters is at least this share navy (dense 3-digit kanji
/// rows at 1500 wide dip to ~0.29, while the rows around the bar are <= 0.05).
const BAR_ROW: f32 = 0.2;

fn crop(image: &RgbImage, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<RgbImage> {
    let (w, h) = (image.width() as f32, image.height() as f32);
    (x0 >= 0.0 && y0 >= 0.0 && x1 <= w && y1 <= h && x0 < x1 && y0 < y1).then(|| {
        imageops::crop_imm(
            image,
            x0 as u32,
            y0 as u32,
            (x1 - x0) as u32,
            (y1 - y0) as u32,
        )
        .to_image()
    })
}

fn luminance(c: [u8; 3]) -> u8 {
    ((299 * u32::from(c[0]) + 587 * u32::from(c[1]) + 114 * u32::from(c[2])) / 1000) as u8
}

/// What lies around a coin's icon: the navy of the price, the light blue of
/// the button, and the white of the coin boxes over the cards.
fn around_coin(c: [u8; 3]) -> bool {
    let [r, g, b] = c;
    navy(c) || (r < 150 && g > 150 && b > 200) || c.iter().all(|&v| v > 200)
}

/// The mean colour of a coin's icon in a square `size` units wide
/// centred at `(x, y)`, what lies around it left out (a blue coin and a silver
/// one look alike with it).
fn mean(image: &RgbImage, x: f32, y: f32, size: f32) -> Option<[f32; 3]> {
    let half = size * unit(image) / 2.0;
    let picture = crop(image, x - half, y - half, x + half, y + half)?;
    let coin: Vec<[u8; 3]> = picture
        .pixels()
        .map(|p| p.0)
        .filter(|&c| !around_coin(c))
        .collect();
    let n = coin.len().max(1) as f32;
    Some([0, 1, 2].map(|i| coin.iter().map(|c| f32::from(c[i])).sum::<f32>() / n))
}

/// The mean colours of the shop's coin icons, left one first.
fn coin_colours(image: &RgbImage) -> Vec<[f32; 3]> {
    let (w, u) = (image.width() as f32, unit(image));
    COINS
        .iter()
        .filter_map(|x| mean(image, w - x * u, COINS_ROW * u, COIN_SIZE))
        .collect()
}

/// The index of the colour in `among` nearest to `colour`.
fn nearest(colour: &[f32; 3], among: &[[f32; 3]]) -> Option<u8> {
    let distance = |c: &[f32; 3]| {
        c.iter()
            .zip(colour)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f32>()
    };
    among
        .iter()
        .enumerate()
        .min_by(|a, b| distance(a.1).total_cmp(&distance(b.1)))
        .and_then(|(i, _)| u8::try_from(i).ok())
}

/// The ids the shops' goods the item list lacks take, past the items': an
/// entry of the equipment list's (チタン撃針) or a currency's (クレジットポイント)
/// own id added to these.
pub const EQUIPMENT_GOODS: i64 = 1_000_000_000;
pub const CURRENCY_GOODS: i64 = 2_000_000_000;

/// The shop whose offers last; the others' reset as the month changes.
pub const LASTING: &str = "カケラ(文字)";

/// A shop's offers as taken, in the order first seen, and when one was last
/// taken (local time, "2026-10-12 15:30:00").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shelf {
    pub read_at: String,
    pub offers: Vec<Offer>,
    /// How many of each coin are held (as `Seen::held`), taken as offers are.
    #[serde(default)]
    pub held: Vec<Option<u64>>,
}

/// Keeps the offers of every shop seen. An offer is taken once the same times
/// left have been read in `CONFIRM` frames in a row.
#[derive(Default)]
pub struct Shelves {
    by_shop: BTreeMap<String, Shelf>,
    /// The times left last read for each shop, item and coin, and in how many
    /// frames in a row.
    streaks: HashMap<(&'static str, i64, u8), (u32, u8)>,
    /// The same for the coins held, by shop and coin.
    held: HashMap<(&'static str, usize), (u64, u8)>,
    /// The coins held as the last frame told them (see `held_now`).
    told: Vec<(&'static str, usize, u64)>,
    /// What the last frame told was bought (see `bought_now`).
    bought: Vec<(&'static str, i64, u8, u32)>,
}

impl Shelves {
    /// Shelves starting from those kept from before.
    pub fn seeded(shelves: BTreeMap<String, Shelf>) -> Self {
        Self {
            by_shop: shelves,
            ..Self::default()
        }
    }

    /// Takes one frame's offers and coins held, seen at local time `now`;
    /// returns whether a shelf changed, which dates it `now`. A shop's lineup is
    /// the month's (see `period`): the first offer or count taken in a new month
    /// clears the offers an earlier month left, but in the `LASTING` shop.
    pub fn observe(&mut self, seen: &Seen, now: &str) -> bool {
        let mut changed = false;
        self.told.clear();
        self.bought.clear();
        // A run is of consecutive frames of the same shop: an unread coin or an
        // offer out of sight breaks its run so isolated misreads never add up.
        self.held.retain(|&(shop, coin), _| {
            shop == seen.shop && seen.held.get(coin).copied().flatten().is_some()
        });
        self.streaks.retain(|&(shop, id, coin), _| {
            shop == seen.shop && seen.offers.iter().any(|o| o.id == id && o.coin == coin)
        });
        for (coin, &count) in seen.held.iter().enumerate() {
            let Some(count) = count else { continue };
            let streak = self.held.entry((seen.shop, coin)).or_insert((count, 0));
            if streak.0 == count {
                streak.1 = streak.1.saturating_add(1);
            } else {
                *streak = (count, 1);
            }
            if streak.1 < CONFIRM {
                continue;
            }
            self.told.push((seen.shop, coin, count));
            let stock = self.by_shop.entry(seen.shop.to_owned()).or_default();
            if stock.held.get(coin) != Some(&Some(count)) {
                // The coins outlast the month; its lineup does not.
                if outdated(stock, seen.shop, now) {
                    stock.offers.clear();
                }
                stock
                    .held
                    .resize(seen.held.len().max(stock.held.len()), None);
                stock.held[coin] = Some(count);
                now.clone_into(&mut stock.read_at);
                changed = true;
            }
        }
        for offer in &seen.offers {
            let streak = self
                .streaks
                .entry((seen.shop, offer.id, offer.coin))
                .or_insert((offer.left, 0));
            if streak.0 == offer.left {
                streak.1 = streak.1.saturating_add(1);
            } else {
                *streak = (offer.left, 1);
            }
            if streak.1 < CONFIRM {
                continue;
            }
            let stock = self.by_shop.entry(seen.shop.to_owned()).or_default();
            if outdated(stock, seen.shop, now) {
                stock.offers.clear();
            }
            let known = stock
                .offers
                .iter()
                .position(|o| o.id == offer.id && o.coin == offer.coin);
            match known {
                Some(i) if stock.offers[i] == *offer => continue,
                Some(i) => {
                    // An earlier month's offers are cleared by here: these are one lineup's.
                    if let Some(times) = stock.offers[i].left.checked_sub(offer.left)
                        && times > 0
                    {
                        self.bought.push((seen.shop, offer.id, offer.coin, times));
                    }
                    stock.offers[i] = *offer;
                }
                None => stock.offers.push(*offer),
            }
            now.clone_into(&mut stock.read_at);
            changed = true;
        }
        changed
    }

    /// The coins held as the last frame taken told them, each read alike in `CONFIRM`
    /// frames in a row by then: the shop, the coin (as `Seen::held`) and the count. Told
    /// with every such frame, and of that frame alone: given out once as each was taken and
    /// only when a shelf changed (until 2026-11-12), a count the item list had since lost
    /// did not come back when its shop was opened again, and one left waiting was taken
    /// later over a newer count.
    pub fn held_now(&self) -> &[(&'static str, usize, u64)] {
        &self.told
    }

    /// What the last frame taken told was bought: the shop, the good, the coin (as
    /// `Offer::coin`) and how many times, the offer's times left gone down by so many
    /// since they were last taken in the shop's month.
    pub fn bought_now(&self) -> &[(&'static str, i64, u8, u32)] {
        &self.bought
    }

    /// Clears in-progress coin and offer confirmation streaks upon leaving the shop screen.
    pub fn clear_streaks(&mut self) {
        self.streaks.clear();
        self.held.clear();
        self.told.clear();
        self.bought.clear();
    }

    /// The shelves by shop.
    pub fn shelves(&self) -> &BTreeMap<String, Shelf> {
        &self.by_shop
    }
}

/// A shop's shelf as the window and the export show it: its coins in id
/// order (the plain coin before the rare, which the screen shows left),
/// whether its offers reset as the month changes, and its goods, what is worth
/// buying first (see `Recognizer::shop_rows`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShopRow {
    pub name: String,
    pub read_at: String,
    pub resets: bool,
    pub coins: Vec<CoinRow>,
    pub goods: Vec<GoodRow>,
}

/// A coin of a shop: its name, its icon's (empty where SchaleDB has none) and
/// how many are held, the item list's count where the coin is an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CoinRow {
    pub name: String,
    pub icon: String,
    pub held: Option<Count>,
    /// The coin as the screen tells it (see `Offer::coin`).
    #[serde(skip)]
    pub at: u8,
}

/// A good of a shop, named, with its icon, what each coin buys of it
/// (`None`: that coin does not), whether every coin bought it up, its rarity
/// (none where unknown) and whether it is a student's eleph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GoodRow {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub offers: Vec<Option<OfferRow>>,
    pub sold: bool,
    pub rarity: Option<Rarity>,
    pub eleph: bool,
}

/// How many more times a coin buys a good, and on what terms (`None`: none
/// in the shops' terms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OfferRow {
    pub left: u32,
    pub price: Option<Price>,
    /// The price read on the card (see `Offer::price`), kept with the shelf.
    #[serde(skip)]
    pub shown: Option<u32>,
    /// The coin as the screen tells it (see `Offer::coin`).
    #[serde(skip)]
    pub coin: u8,
}

impl ShopRow {
    /// The shelf the row shows.
    pub fn shelf(&self) -> Shelf {
        let mut held = vec![None; self.coins.len()];
        for coin in &self.coins {
            held[usize::from(coin.at)] = match coin.held {
                Some(Count::Exact(n)) => Some(u64::from(n)),
                _ => None,
            };
        }
        Shelf {
            held,
            read_at: self.read_at.clone(),
            offers: self
                .goods
                .iter()
                .flat_map(|g| {
                    g.offers.iter().flatten().map(|o| Offer {
                        id: g.id,
                        coin: o.coin,
                        left: o.left,
                        price: o.shown,
                    })
                })
                .collect(),
        }
    }
}

/// The goods on `offers`, in id order, each with the offer of every coin; there
/// are `coins` coins or as many as the offers name.
pub fn goods(offers: &[Offer], coins: usize) -> Vec<(i64, Vec<Option<Offer>>)> {
    let width = offers
        .iter()
        .map(|o| usize::from(o.coin) + 1)
        .max()
        .unwrap_or(0)
        .max(coins);
    let mut by_id: BTreeMap<i64, Vec<Option<Offer>>> = BTreeMap::new();
    for offer in offers {
        by_id.entry(offer.id).or_insert_with(|| vec![None; width])[usize::from(offer.coin)] =
            Some(*offer);
    }
    by_id.into_iter().collect()
}

/// The year and month of a local time ("2026-10").
/// The hour of the 1st the shops reset at.
const RESET_HOUR: u32 = 4;

/// The month a local time ("2026-10-26 11:06:37") falls in for the shops, as
/// "2026-10": the shops reset on the 1st at 4:00, so its first hours are the
/// month before's.
pub fn period(at: &str) -> String {
    let field = |from: usize, to: usize| at.get(from..to).and_then(|s| s.parse::<u32>().ok());
    let (Some(year), Some(month), Some(day), Some(hour)) =
        (field(0, 4), field(5, 7), field(8, 10), field(11, 13))
    else {
        return at.get(..7).unwrap_or(at).to_owned();
    };
    let (year, month) = match (day, month) {
        (1, 1) if hour < RESET_HOUR => (year - 1, 12),
        (1, _) if hour < RESET_HOUR => (year, month - 1),
        _ => (year, month),
    };
    format!("{year:04}-{month:02}")
}

/// Whether `stock`, last changed in a month before `now`'s, holds a lineup the
/// shop has since reset (all but `LASTING` reset).
fn outdated(stock: &Shelf, shop: &str, now: &str) -> bool {
    shop != LASTING && period(&stock.read_at) != period(now)
}

/// The item a card shows, from its icon (`Ok` the icon, `Err` the icons it
/// could be); icons index `drawn`, the items each draws. Measured on
/// 2026-10-14 over the shop fixtures, the icon alone tells every offer that
/// the names, read by Windows' OCR then, told. An icon not told from others
/// alike (the tiers' blueprint boxes, measured on 2026-10-16) tells the one
/// item among theirs that the shop sells at the card's price (`sold_at`).
pub fn decide(
    icon: Result<usize, Vec<usize>>,
    drawn: &[Vec<i64>],
    sold_at: impl Fn(i64) -> bool,
) -> Option<i64> {
    let could: Vec<i64> = match icon {
        Ok(icon) => match drawn[icon].as_slice() {
            [only] => return Some(*only),
            items => items.to_vec(),
        },
        Err(icons) => icons
            .iter()
            .flat_map(|&i| drawn[i].iter().copied())
            .collect(),
    };
    match could
        .into_iter()
        .filter(|&id| sold_at(id))
        .collect::<Vec<_>>()[..]
    {
        [only] => Some(only),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-10-12 22:00:00";

    fn seen(shop: &'static str, offers: &[Offer]) -> Seen {
        Seen {
            shop,
            offers: offers.to_vec(),
            held: Vec::new(),
            cards: Vec::new(),
        }
    }

    #[test]
    fn the_coins_held_are_taken_once_read_alike_in_a_row() {
        let mut shelves = Shelves::default();
        let held = |counts: &[Option<u64>]| Seen {
            shop: "総力戦",
            offers: Vec::new(),
            held: counts.to_vec(),
            cards: Vec::new(),
        };
        // A misread frame between restarts the count.
        for counts in [[Some(530), None], [Some(580), None], [Some(530), None]] {
            assert!(!shelves.observe(&held(&counts), NOW));
        }
        for _ in 1..CONFIRM - 1 {
            assert!(!shelves.observe(&held(&[Some(530), None]), NOW));
        }
        assert!(shelves.observe(&held(&[Some(530), Some(5940)]), NOW));
        assert_eq!(shelves.shelves()["総力戦"].held, [Some(530), None]);
        // A count is told with every frame it reads so in, from the frame it is taken.
        assert_eq!(shelves.held_now(), [("総力戦", 0, 530)]);
        shelves.observe(&held(&[Some(530), Some(5940)]), NOW);
        assert_eq!(shelves.held_now(), [("総力戦", 0, 530)]);
        shelves.observe(&held(&[Some(530), Some(5940)]), NOW);
        assert_eq!(
            shelves.held_now(),
            [("総力戦", 0, 530), ("総力戦", 1, 5940)]
        );
        // A frame that does not read a coin tells nothing of it, however long it read alike
        // before: the count may be another by now.
        shelves.observe(&held(&[None, Some(5940)]), NOW);
        assert_eq!(shelves.held_now(), [("総力戦", 1, 5940)]);
        // Another shop's frame tells its own coins alone.
        let other = Seen {
            shop: "大決戦",
            offers: Vec::new(),
            held: vec![Some(7)],
            cards: Vec::new(),
        };
        shelves.observe(&other, NOW);
        assert_eq!(shelves.held_now(), []);
    }

    #[test]
    fn frames_apart_never_confirm_coins_or_offers() {
        let mut shelves = Shelves::default();
        let coin_frame = |count: Option<u64>| Seen {
            shop: "総力戦",
            offers: Vec::new(),
            held: vec![count],
            cards: Vec::new(),
        };
        for _ in 0..CONFIRM {
            assert!(!shelves.observe(&coin_frame(Some(999)), NOW));
            assert!(!shelves.observe(&coin_frame(None), NOW));
        }
        assert!(!shelves.shelves().contains_key("総力戦"));

        for _ in 0..CONFIRM {
            assert!(!shelves.observe(&seen("総力戦", &[offer(1, 0, 2)]), NOW));
            assert!(!shelves.observe(&seen("総力戦", &[offer(2, 0, 5)]), NOW));
        }
        assert!(!shelves.shelves().contains_key("総力戦"));
    }

    fn offer(id: i64, coin: u8, left: u32) -> Offer {
        Offer {
            id,
            coin,
            left,
            price: None,
        }
    }

    #[test]
    fn an_offer_is_taken_once_frames_agree() {
        let mut shelves = Shelves::default();
        let book = offer(1, 1, 40);
        for _ in 1..CONFIRM {
            assert!(!shelves.observe(&seen("総力戦", &[book]), NOW));
        }
        assert!(shelves.observe(&seen("総力戦", &[book]), NOW));
        assert_eq!(shelves.shelves()["総力戦"].offers, [book]);
        assert_eq!(shelves.shelves()["総力戦"].read_at, NOW);
        // A misread frame changes nothing; the same coin's twin is its own offer.
        assert!(!shelves.observe(&seen("総力戦", &[offer(1, 1, 4)]), NOW));
        let twin = offer(1, 0, 5);
        for _ in 0..CONFIRM {
            shelves.observe(&seen("総力戦", &[book, twin]), NOW);
        }
        assert_eq!(shelves.shelves()["総力戦"].offers, [book, twin]);
    }

    /// A purchase is told with the frame that takes an offer's times left gone down, and by
    /// how many; times left gone up, or taken first in a new month, tell of none.
    #[test]
    fn purchases_are_told_as_the_times_left_go_down() {
        let mut shelves = Shelves::default();
        let mut taken = |left: u32, now: &str| {
            for _ in 0..CONFIRM {
                shelves.observe(&seen("総力戦", &[offer(1, 1, left)]), now);
            }
            let bought = shelves.bought_now().to_vec();
            shelves.observe(&seen("総力戦", &[offer(1, 1, left)]), now);
            assert!(shelves.bought_now().is_empty(), "told with one frame alone");
            bought
        };
        assert_eq!(taken(5, NOW), [], "an offer first seen");
        assert_eq!(taken(3, NOW), [("総力戦", 1, 1, 2)]);
        assert_eq!(taken(4, NOW), [], "times left gone up");
        assert_eq!(taken(2, "2026-11-02 10:00:00"), [], "a new month's lineup");
        assert_eq!(taken(0, "2026-11-02 10:05:00"), [("総力戦", 1, 1, 2)]);
    }

    #[test]
    fn goods_go_in_id_order_with_an_offer_for_each_coin() {
        let offers = [offer(4000, 1, 40), offer(3000, 0, 12), offer(4000, 0, 16)];
        assert_eq!(
            goods(&offers, 2),
            [
                (3000, vec![Some(offer(3000, 0, 12)), None]),
                (
                    4000,
                    vec![Some(offer(4000, 0, 16)), Some(offer(4000, 1, 40))]
                ),
            ]
        );
        // A shop without terms has as many coins as its offers name.
        assert_eq!(
            goods(&[offer(1, 0, 5)], 0),
            [(1, vec![Some(offer(1, 0, 5))])]
        );
    }

    #[test]
    fn a_shops_month_starts_on_the_first_at_four() {
        assert_eq!(period("2026-10-26 11:06:37"), "2026-10");
        assert_eq!(period("2026-11-01 03:59:59"), "2026-10");
        assert_eq!(period("2026-11-01 04:00:00"), "2026-11");
        assert_eq!(period("2026-01-01 00:30:00"), "2025-12");
        assert_eq!(period("2026-10-01 03:00:00"), "2026-09");
        assert_eq!(period(""), "");
    }

    #[test]
    fn a_coin_count_taken_dates_the_shelf_and_starts_its_month() {
        let mut shelves = Shelves::seeded(BTreeMap::from([(
            "総力戦".to_owned(),
            Shelf {
                read_at: "2026-10-26 11:06:37".to_owned(),
                offers: vec![offer(1, 1, 40)],
                held: vec![Some(380), Some(2350)],
            },
        )]));
        let held = |counts: &[Option<u64>]| Seen {
            shop: "総力戦",
            offers: Vec::new(),
            held: counts.to_vec(),
            cards: Vec::new(),
        };
        // Coins held alike change nothing, not even the time.
        for _ in 0..CONFIRM {
            assert!(!shelves.observe(&held(&[Some(380), Some(2350)]), "2026-10-26 11:30:00"));
        }
        assert_eq!(shelves.shelves()["総力戦"].read_at, "2026-10-26 11:06:37");
        // Another count dates the shelf, its offers kept within the month.
        for _ in 0..CONFIRM {
            shelves.observe(&held(&[Some(380), Some(1800)]), "2026-10-26 12:00:00");
        }
        let shelf = shelves.shelves()["総力戦"].clone();
        assert_eq!(shelf.read_at, "2026-10-26 12:00:00");
        assert_eq!(shelf.held, [Some(380), Some(1800)]);
        assert_eq!(shelf.offers, [offer(1, 1, 40)]);
        // In a new month the first count taken drops the last month's offers.
        for _ in 0..CONFIRM {
            shelves.observe(&held(&[Some(380), Some(1900)]), "2026-11-01 04:10:00");
        }
        let shelf = shelves.shelves()["総力戦"].clone();
        assert_eq!(shelf.read_at, "2026-11-01 04:10:00");
        assert_eq!(shelf.offers, []);
        assert_eq!(shelf.held, [Some(380), Some(1900)]);
    }

    #[test]
    fn a_new_month_clears_the_shops_that_reset() {
        let last_month = |offers: Vec<Offer>| Shelf {
            read_at: "2026-10-31 23:00:00".to_owned(),
            offers,
            held: Vec::new(),
        };
        let mut shelves = Shelves::seeded(BTreeMap::from([
            (
                "総力戦".to_owned(),
                last_month(vec![offer(1, 0, 0), offer(2, 0, 0)]),
            ),
            (
                "カケラ(文字)".to_owned(),
                last_month(vec![offer(3, 0, 0), offer(4, 0, 1)]),
            ),
        ]));
        // Till 4:00 on the 1st it is still the month before.
        for _ in 0..CONFIRM {
            shelves.observe(&seen("総力戦", &[offer(2, 0, 1)]), "2026-11-01 03:59:00");
        }
        assert_eq!(
            shelves.shelves()["総力戦"].offers,
            [offer(1, 0, 0), offer(2, 0, 1)]
        );
        let now = "2026-11-01 04:00:00";
        for _ in 0..CONFIRM {
            shelves.observe(&seen("総力戦", &[offer(1, 0, 0)]), now);
        }
        for _ in 0..CONFIRM {
            shelves.observe(&seen("カケラ(文字)", &[offer(3, 0, 0)]), now);
        }
        let shelf = |shop: &str| shelves.shelves()[shop].clone();
        assert_eq!(shelf("総力戦").offers, [offer(1, 0, 0)]);
        assert_eq!(shelf("総力戦").read_at, now);
        assert_eq!(
            shelf("カケラ(文字)").offers,
            [offer(3, 0, 0), offer(4, 0, 1)]
        );
    }

    #[test]
    fn the_icon_tells_the_item_when_it_draws_one() {
        // Icon 0 draws item 1, icon 2 both items 3 and 4.
        let drawn = [vec![1], vec![2], vec![3, 4]];
        let none = |_: i64| false;
        assert_eq!(decide(Ok(0), &drawn, none), Some(1));
        assert_eq!(decide(Ok(2), &drawn, none), None);
        assert_eq!(decide(Err(vec![0, 1]), &drawn, none), None);
    }

    /// An icon not told from others alike (the tiers' blueprint boxes) tells
    /// the one item among theirs the shop sells at the price the card shows;
    /// none or two such leave it untold.
    #[test]
    fn an_icon_like_others_tells_the_item_sold_at_the_card_price() {
        // Icon 0 draws item 1, icon 1 item 2, icon 2 both items 3 and 4.
        let drawn = [vec![1], vec![2], vec![3, 4]];
        let terms = [(1, 300), (2, 480), (3, 840), (4, 840)];
        let at = |price: u32| move |id: i64| terms.contains(&(id, price));
        assert_eq!(decide(Err(vec![0, 1]), &drawn, at(480)), Some(2));
        assert_eq!(decide(Err(vec![0, 2]), &drawn, at(840)), None);
        assert_eq!(decide(Ok(2), &drawn, at(840)), None);
        // An item of that price the icon cannot be.
        assert_eq!(decide(Err(vec![1, 2]), &drawn, at(300)), None);
    }

    #[test]
    fn bars_keep_adjacent_bought_up_cards_apart_reach_through_dense_text_and_reject_tall_tabs() {
        use image::imageops::{FilterType, resize};
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let at_1550 = |rel: &str| {
            let raw = image::open(fixtures.join(rel)).unwrap().to_rgb8();
            let scale = 1550.0 / screen::drawn_width(&raw);
            let (w, h) = (
                (raw.width() as f32 * scale).round() as u32,
                (raw.height() as f32 * scale).round() as u32,
            );
            screen::normalize(&resize(&raw, w, h, FilterType::Triangle)).into_owned()
        };

        let jukutatsu = at_1550("android/jukutatsu.png");
        let u = unit(&jukutatsu);
        let j_bars: Vec<Bar> = bars(&jukutatsu)
            .into_iter()
            .filter(|b| card_area(&jukutatsu, b).is_some())
            .collect();
        assert_eq!(j_bars.len(), 4, "{j_bars:?}");
        assert!(
            j_bars.iter().all(|b| (b.right - b.left) as f32 <= 0.23 * u),
            "fused multi-card bar in {j_bars:?}"
        );

        let kakera = at_1550("shops/kakera-2.png");
        let k_bars = bars(&kakera)
            .into_iter()
            .filter(|b| card_area(&kakera, b).is_some())
            .count();
        assert_eq!(k_bars, 8);

        let ninmu = screen::normalize(
            &image::open(fixtures.join("titles/ninmu-normal.png"))
                .unwrap()
                .to_rgb8(),
        )
        .into_owned();
        assert!(bars(&ninmu).is_empty(), "{:?}", bars(&ninmu));
    }

    #[test]
    fn icon_area_places_each_kakera_card_between_title_and_bar() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for (rel, expected) in [
            ("shops/kakera-1.png", 4usize),
            ("shops/kakera-2.png", 8usize),
            ("shops/kakera-3.png", 8usize),
        ] {
            let raw = image::open(fixtures.join(rel)).unwrap().to_rgb8();
            let img = screen::normalize(&raw).into_owned();
            let u = unit(&img);
            let vp = crate::guide::Viewport::new(img.width(), img.height()).unwrap();
            let cards: Vec<Bar> = bars(&img)
                .into_iter()
                .filter(|b| card_area(&img, b).is_some())
                .collect();
            assert_eq!(cards.len(), expected, "{rel}");
            for bar in cards {
                let area = icon_area(&img, &bar).expect("icon_area valid");
                let buy = buy_area(&img, &bar).expect("buy_area valid");
                let (_, name_bottom_ref) =
                    vp.unproject((bar.left as f32, bar.top as f32 + NAME.1 * u), Anchor::Top);
                assert!(
                    area.2 > area.0 && area.3 > area.1,
                    "{rel}: non-empty icon_area {area:?}"
                );
                assert!(
                    area.1 > name_bottom_ref,
                    "{rel}: icon top {} must lie below card title bottom {}",
                    area.1,
                    name_bottom_ref
                );
                assert!(
                    area.3 < buy.1,
                    "{rel}: icon bottom {} must lie above purchase button {}",
                    area.3,
                    buy.1
                );
            }
        }
    }

    #[test]
    fn arena_shop_reads_only_eleph_cards_as_eleph_and_never_triggers_shelf_read() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures.join("titles/shop-senjutsu.png"))
            .unwrap()
            .to_rgb8();

        // Full 16:9 normalized + 4:3 1280x960 letterboxed/top-aligned frame.
        let norm_16x9 = screen::normalize(&raw).into_owned();
        let scaled_1280 = imageops::resize(&raw, 1280, 720, imageops::FilterType::Triangle);
        let mut frame_4x3 = RgbImage::from_pixel(1280, 960, image::Rgb([0, 0, 0]));
        imageops::overlay(&mut frame_4x3, &scaled_1280, 0, 0);

        for (label, frame) in [("16:9", &norm_16x9), ("4:3 1280x960", &frame_4x3)] {
            assert_eq!(
                rec.read_shop(frame),
                None,
                "{label}: 戦術対抗戦 must stay overlay-only and never populate Shelves"
            );
            assert_eq!(
                rec.read_title(frame),
                Some(ARENA_SCREEN),
                "{label}: title + chosen menu entry must resolve to 戦術対抗戦"
            );
            let pairs = price_bars(frame);
            assert_eq!(pairs.len(), 8, "{label}: all 8 bar-less cards detected");
            let cards = rec
                .read_arena_shop(frame)
                .expect("read_arena_shop reads 戦術対抗戦");
            let elephs: Vec<i64> = cards.iter().filter(|c| c.eleph).map(|c| c.id).collect();
            let non_elephs: Vec<i64> = cards.iter().filter(|c| !c.eleph).map(|c| c.id).collect();
            let student_id = |name: &str| {
                rec.students()
                    .iter()
                    .find(|(_, n)| n == name)
                    .unwrap_or_else(|| panic!("student {name} exists"))
                    .0
            };
            assert_eq!(
                elephs,
                vec![student_id("シズコ"), student_id("フウカ")],
                "{label}: only シズコ and フウカ cards are flagged as eleph"
            );
            assert!(
                non_elephs.len() >= 4,
                "{label}: non-eleph report/credit cards are recognized as eleph=false, got {non_elephs:?}"
            );
        }
    }

    #[test]
    fn month_end_shop_visible_cards_flag_only_student_elephs() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        for (rel, expected_shop, expected_elephs, expected_non_elephs) in [
            ("shops/souryokusen-end.png", "総力戦", 1usize, 2usize),
            ("shops/daikessen.png", "大決戦", 0, 8),
            ("shops/goudou-end.png", "合同火力演習", 0, 3),
            ("shops/shimeitehai.png", "指名手配", 0, 8),
            ("shops/shimeitehai-2.png", "指名手配", 4, 0),
            ("shops/jukutatsu.png", "熟達証書", 8, 0),
            ("shops/jukutatsu-end.png", "熟達証書", 3, 1),
        ] {
            let raw = image::open(fixtures.join(rel)).unwrap().to_rgb8();
            let img = screen::normalize(&raw).into_owned();
            let seen = rec
                .read_shop(&img)
                .unwrap_or_else(|| panic!("{rel} reads as shop"));
            assert_eq!(seen.shop, expected_shop, "{rel}");
            let elephs = seen.cards.iter().filter(|c| c.eleph).count();
            let non_elephs = seen.cards.iter().filter(|c| !c.eleph).count();
            assert_eq!(
                (elephs, non_elephs),
                (expected_elephs, expected_non_elephs),
                "{rel}: eleph vs non-eleph split"
            );
        }
    }
}
