//! Reads a student's training from the student detail screen (the 基本情報 tab).
//!
//! The screen keeps its layout at any 16:9 window size, so each field sits at
//! a fixed place measured in window heights from the left or the right edge.
//! The name is told among the students' names (`name`); the short texts
//! ("Lv.65", "T10", "MAX") are read character by character against references
//! from labeled screenshots (`glyph`). A field that cannot be read for sure is
//! left unknown.

pub mod name;
pub mod roster;

use image::RgbImage;
use serde::{Deserialize, Serialize};

use crate::{
    glyph::{self, Fonts, Ground, Ink, Rect, Style},
    screen::{self, Anchor},
};

/// A student's training as the 基本情報 tab shows it; `None` where a field
/// could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Training {
    pub level: Option<u8>,
    /// Rarity, 1 to 5 stars.
    pub rarity: Option<u8>,
    pub bond: Option<u8>,
    /// EX (up to 5), normal, passive and sub skills (up to 10).
    pub skills: [Option<u8>; 4],
    /// The unique weapon; `Some(None)` while it is locked (under 5 stars).
    /// Left out of the window's data when unknown, so it stays apart from
    /// locked (`null`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub weapon: Option<Option<Weapon>>,
    /// The three equipment slots.
    pub equipment: [Option<Gear>; 3],
    /// The favourite item's tier, 0 when none is equipped.
    pub gear: Option<u8>,
    /// Ability release (能力解放) of HP, attack and healing, 0 when not released.
    pub ability: [Option<u8>; 3],
}

/// A field that is there, `null` or not: `Some` of what it holds (a missing
/// field is `None` by its default).
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Weapon {
    pub level: u8,
    pub stars: u8,
}

/// An equipment slot's piece: its tier. Its level is not read (the user's
/// call, 2026-10-16: "装備欄の既存レベルは読まずに捨てるようにしてください").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gear {
    pub tier: u8,
}

/// A part of the screen in units (window heights at 16:9, see `screen::unit`):
/// across from `x.0` to `x.1` away from the left (or the right) edge, down from
/// `y.0` to `y.1`, kept to `anchor`.
#[derive(Debug, Clone, Copy)]
pub struct Area {
    pub from_right: bool,
    pub x: (f32, f32),
    pub y: (f32, f32),
    pub anchor: Anchor,
}

/// A part of the name plate, at the bottom left.
const fn on_plate(x: (f32, f32), y: (f32, f32)) -> Area {
    Area {
        from_right: false,
        x,
        y,
        anchor: Anchor::Bottom,
    }
}

/// A part of the panel, at the middle right.
const fn on_panel(x: (f32, f32), y: (f32, f32)) -> Area {
    Area {
        from_right: true,
        x,
        y,
        anchor: Anchor::Middle,
    }
}

/// The name plate's row: the bond heart, the name and the rarity stars (the
/// name's own columns are `name::COLUMNS`).
pub const NAME: Area = on_plate((0.04, 0.48), (0.76, 0.83));
const BOND: Area = on_plate((0.0624, 0.0944), (0.786, 0.807));
const RARITY: Area = on_plate((0.364, 0.474), (0.789, 0.818));
/// The level on the name plate, which every tab of the student screen shows.
pub const LEVEL: Area = on_plate((0.048, 0.116), (0.827, 0.856));
/// HP and attack on the first row, healing on the second, each with its
/// ability release ("Lv.25") after the value.
/// Below the "MAX" tag that tops a fully released badge.
const ABILITY: [Area; 3] = [
    on_panel((0.834, 0.498), (0.324, 0.350)),
    on_panel((0.498, 0.258), (0.324, 0.350)),
    on_panel((0.498, 0.258), (0.373, 0.398)),
];
const SKILLS: [Area; 4] = [
    on_panel((0.815, 0.727), (0.558, 0.590)),
    on_panel((0.666, 0.578), (0.558, 0.590)),
    on_panel((0.519, 0.431), (0.558, 0.590)),
    on_panel((0.372, 0.284), (0.558, 0.590)),
];
const SKILL_MAX: [u8; 4] = [5, 10, 10, 10];
const WEAPON_LEVEL: Area = on_panel((0.698, 0.614), (0.629, 0.659));
/// Room for four stars, which stand right-aligned.
const WEAPON_STARS: Area = on_panel((0.400, 0.258), (0.706, 0.740));
/// The tier badges at the bottom left of the pieces, whole with a few pixels
/// to spare (measured on 2026-10-12: the gear's badge spans 0.444 to 0.406
/// from the right, 0.854 to 0.879 down); a badge cut at its edge reads no
/// longer once the capture moves a pixel.
const EQUIPMENT_TIER: [Area; 3] = [
    on_panel((0.834, 0.770), (0.851, 0.883)),
    on_panel((0.705, 0.638), (0.851, 0.883)),
    on_panel((0.576, 0.506), (0.851, 0.883)),
];
/// The favorite item's badge, "T1" or "T2"; its picture, blue in places,
/// stands right of and above it.
const GEAR_TIER: Area = on_panel((0.447, 0.402), (0.851, 0.883));
/// An ability release's slate badge covers at least this share of its `ABILITY`
/// area (measured on 2026-10-15 over the student fixtures, down to 1280 wide:
/// none without one; 0.105 or more with one).
const ABILITY_BADGE: f32 = 0.03;
/// A pixel darker than this share of an `ABILITY` row's ground (its 90th percentile of
/// brightness) is dark; a row with no badge holds less than `NO_BADGE` of them. Measured on
/// 2026-11-10 over the student fixtures: the stat's text alone 0.105 to 0.195 of the row,
/// with a badge 0.311 to 0.362.
const DARKER: f32 = 0.75;
const NO_BADGE: f32 = 0.25;
/// The badge's blue covers at least this share of `GEAR_TIER` where there is a
/// favorite item (measured on 2026-10-14 over the student fixtures: none
/// without one; 0.19 to 0.27 with one, 0.19 on a phone's H.264 video).
const GEAR_BADGE: f32 = 0.05;

/// Every area the screen is read in.
pub fn areas() -> Vec<Area> {
    let mut all = vec![
        NAME,
        BOND,
        RARITY,
        LEVEL,
        WEAPON_LEVEL,
        WEAPON_STARS,
        GEAR_TIER,
    ];
    all.extend(ABILITY);
    all.extend(SKILLS);
    all.extend(EQUIPMENT_TIER);
    all
}

/// The pixel rectangle of `area` in `image`.
pub fn rect(image: &RgbImage, area: Area) -> Option<Rect> {
    let (w, h) = (image.width() as f32, image.height() as f32);
    let unit = screen::unit(image.width(), image.height());
    let (x0, x1) = if area.from_right {
        (w - area.x.0 * unit, w - area.x.1 * unit)
    } else {
        (area.x.0 * unit, area.x.1 * unit)
    };
    let origin = area.anchor.origin(image.height(), unit);
    let (y0, y1) = (origin + area.y.0 * unit, origin + area.y.1 * unit);
    (x0 >= 0.0 && x1 <= w && y0 >= 0.0 && y1 <= h && x0 < x1)
        .then_some((x0 as u32, y0 as u32, x1 as u32, y1 as u32))
}

pub(crate) fn luminance(c: [u8; 3]) -> f32 {
    0.299 * f32::from(c[0]) + 0.587 * f32::from(c[1]) + 0.114 * f32::from(c[2])
}

/// The light text on the dark name plate ("Lv.65"). Its soft edges are left
/// out, or neighbours of the italic font touch more ("21", "22"). Measured on
/// 2026-10-12 over the level samples: above 150 "21" reads as nothing, above
/// 220 no character is cut out at all; 200 reads every sample. On a Pixel 9's
/// stream 1920 long, read at 1600, the thin "9" of "90" lay as near a "0"
/// above 200 (its own 15, the "0" 22); above 170 its own 4, the "0" 16
/// (measured on 2026-10-24).
const LIGHT: Ink = |c| c.iter().all(|&v| v > 170);
/// The dark digits in the bond heart, greyer than the navy plate around it,
/// which a phone's safe area found a pixel or two off brings into `BOND`
/// (measured on 2026-10-24 on a Pixel 9's stream: the digits' blue exceeds
/// their red by 20 to 50, the plate's by 90 to 110). Below 125, not 100: on
/// its stream 1920 long the strokes thin and a "5" broke its bar off.
const DARK: Ink = |c| luminance(c) < 125.0 && i32::from(c[2]) - i32::from(c[0]) < 60;
/// The navy skill levels ("Lv.7").
const NAVY: Ink = |c| luminance(c) < 130.0 && c[2] >= c[0];
/// The white fill of the weapon's italic level, whose outlines touch, by its
/// brightness: enclosed by the outline
/// (`Style::enclosed`), the light card around it is left out, which a video
/// dims as far as the fill. Measured on 2026-10-15 over the student fixtures
/// scaled to 1920 wide and a tablet's stream: 225 reads the most; at 200 the
/// fill joins the card through the outline's light edge, at 235 the stream's
/// dimmed fill is lost.
const LIT: Ink = |c| luminance(c) >= 225.0;
/// The blue of the tier badges, by which the favourite item's is told.
const BLUE: Ink = |c| i32::from(c[2]) - i32::from(c[0]) > 90 && c[2] > 150;
/// The tier ("T10") and the ring around it, darker than the white badge: by
/// its brightness, which a video keeps where it halves the colour (on a
/// tablet's stream 1920 wide, 100 to 145 against 245 and more).
const TIER: Ink = |c| luminance(c) < 190.0;
/// The slate blue badge of an ability release; the navy of the stats beside
/// it is darker and greyer.
const SLATE: Ink =
    |c| i32::from(c[2]) - i32::from(c[0]) > 60 && (80.0..120.0).contains(&luminance(c));
/// The ability release's yellow text ("Lv.25") by its brightness on the badge
/// (on a tablet's stream 1920 wide, 180 to 227 against the badge's 96).
const ON_SLATE: Ink = |c| luminance(c) > 160.0;
/// The gold "MAX" of a skill at its highest level, yellower than it is
/// blue by a margin a video keeps where it halves the colour: on a Pixel 9's
/// stream 1920 long, its blue rises past 120 (measured on 2026-10-24 over the
/// student fixtures drawn 1500 to 2220 wide: "MAX" 0.0126 of the label or
/// more, by blue under 120 0.0026; every "Lv.N" none).
const GOLD: Ink = |c| c[0] > 180 && c[1] > 150 && i32::from(c[0]) - i32::from(c[2]) > 80;
/// The rarity stars.
const STAR: Ink = |c| c[0] > 220 && c[1] > 150 && c[2] < 100;
/// The unique weapon's stars.
const WEAPON_STAR: Ink = |c| c[2] > 220 && c[1] > 180 && c[0] < 180;
const fn style(
    ink: Ink,
    tall: f32,
    width: f32,
    widest: f32,
    framed: bool,
    ground: Ground,
    skew: f32,
) -> Style {
    Style {
        ink,
        tall,
        framed,
        ground,
        widest,
        width,
        skew,
        entire: false,
        within: None,
        line: true,
    }
}

/// Characters never wider than this share of their height are left whole.
const WHOLE: f32 = 1.2;

/// The text styles by name (`Fonts` holds references under it). The italic
/// font of the level draws neighbours touching ("Lv", "90"): it is stood
/// upright first (a skew of 0.15, measured on 2026-10-12 over the level
/// samples: the evaluation characters lie within 5.0 of their own references
/// and at most 0.19 of the way to the next one, where 0.12 or 0.2 leave 0.8
/// and 0.52, and 0.25 misreads "56"), then cut apart by width. The white
/// italic level of the weapon is read by its fill, which its outlines keep
/// apart.
pub const STYLES: &[(&str, Style)] = &[
    (
        "level",
        Style {
            entire: true,
            ..style(LIGHT, 0.5, 0.62, f32::INFINITY, false, Ground::Free, 0.15)
        },
    ),
    (
        "bond",
        // Its digits touch where a stream thickens them ("34" one part):
        // cut by width.
        style(DARK, 0.5, 0.62, 2.0, false, Ground::Free, 0.0),
    ),
    (
        "skill",
        style(NAVY, 0.5, WHOLE, 1.3, false, Ground::Free, 0.0),
    ),
    (
        "weapon",
        Style {
            ..style(LIT, 0.5, WHOLE, 1.3, false, Ground::Around, 0.0)
        },
    ),
    (
        "tier",
        Style {
            entire: true,
            ..style(TIER, 0.5, 0.62, 1.6, true, Ground::Free, 0.0)
        },
    ),
    // The ability's digits touch on a stream ("25" one part): kept, and cut
    // by width.
    (
        "ability",
        Style {
            within: Some(SLATE),
            ..style(ON_SLATE, 0.5, 0.62, 2.6, false, Ground::Around, 0.0)
        },
    ),
];

fn style_of(name: &str) -> Style {
    STYLES
        .iter()
        .find(|(s, _)| *s == name)
        .map(|&(_, s)| s)
        .expect("every style name the readers ask for is in STYLES")
}

/// Extracts glyph shapes of `style` inside `area`, scaling the local text crop up to the `1500`-wide
/// reference scale of `data/glyphs-1500.*` when `image` draws the game at `1280..1499` wide (so
/// 4-neighbor `thin_away` badge-ring erosion and stroke widths match the `1500` bank).
fn shapes_in(image: &RgbImage, name: &str, area: Area) -> Option<Vec<Vec<f32>>> {
    let r @ (x0, y0, x1, y1) = rect(image, area)?;
    let style = style_of(name);
    let drawn_w = screen::drawn_width(image);
    if drawn_w >= 1500.0 {
        return Some(glyph::shapes(image, r, style));
    }
    let pad = 2u32;
    let px0 = x0.saturating_sub(pad);
    let py0 = y0.saturating_sub(pad);
    let px1 = (x1 + pad).min(image.width());
    let py1 = (y1 + pad).min(image.height());
    let crop = image::imageops::crop_imm(image, px0, py0, px1 - px0, py1 - py0).to_image();
    let scale = 1500.0 / drawn_w;
    let uw = ((crop.width() as f32 * scale).round() as u32).max(1);
    let uh = ((crop.height() as f32 * scale).round() as u32).max(1);
    let scaled = image::imageops::resize(&crop, uw, uh, image::imageops::FilterType::CatmullRom);
    let sx0 = (((x0 - px0) as f32 * scale).round() as u32).min(uw);
    let sy0 = (((y0 - py0) as f32 * scale).round() as u32).min(uh);
    let sx1 = (((x1 - px0) as f32 * scale).round() as u32).clamp(sx0, uw);
    let sy1 = (((y1 - py0) as f32 * scale).round() as u32).clamp(sy0, uh);
    (sx0 < sx1 && sy0 < sy1).then(|| glyph::shapes(&scaled, (sx0, sy0, sx1, sy1), style))
}

/// The text of `style` in `area`.
fn text(image: &RgbImage, fonts: &Fonts, name: &str, area: Area) -> Option<String> {
    let shapes = shapes_in(image, name, area)?;
    if shapes.is_empty() {
        return Some(String::new());
    }
    fonts.read(name, &shapes)
}

/// The number after `prefix` in the text of `style` in `area`.
fn number(image: &RgbImage, fonts: &Fonts, style: &str, prefix: &str, area: Area) -> Option<u8> {
    let shapes = shapes_in(image, style, area)?;
    let most = if style == "bond" { MOST_BOND } else { MOST };
    after_prefix(fonts, style, &shapes, prefix)?
        .parse()
        .ok()
        .filter(|&n| (1..=most).contains(&n))
}

/// The most a number of the student screen comes to: two digits (a level of
/// 90, a weapon's 60), a bond's 100. A "0" come apart in two halves reads as
/// two "1"s (an equipment's "Lv.20", when it was read, read "211" at 1680
/// wide, 2026-10-16).
const MOST: u8 = 99;
const MOST_BOND: u8 = 100;

/// The text after `prefix` that `shapes` spell in `style`: the prefix's last
/// letter nearest to what it is, at its place, anchoring the rest, which is
/// told strictly (see `Fonts::read`); the letters before it need only be
/// there. A stream blurs a level's "L" past what a digit may lie from its
/// references (23 in an equipment slot on a tablet's stream 1920 wide, when
/// its level was read), or breaks its foot off, while the digits keep to
/// theirs. The last
/// letter is not looked for farther on (a piece of a digit may lie nearest
/// it).
fn after_prefix(fonts: &Fonts, style: &str, shapes: &[Vec<f32>], prefix: &str) -> Option<String> {
    let (head, rest) = shapes.split_at_checked(prefix.chars().count())?;
    let anchored = match (head.last(), prefix.chars().last()) {
        (Some(shape), Some(c)) => fonts.nearest(style, shape) == Some(c),
        _ => true,
    };
    anchored.then(|| fonts.read(style, rest))?
}

/// How many pixels of `ink` `area` holds.
fn count(image: &RgbImage, area: Area, ink: Ink) -> Option<usize> {
    let (x0, y0, x1, y1) = rect(image, area)?;
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let (b0, b1) = (x0 as usize * 3, x1 as usize * 3);
    let mut hits = 0usize;
    for y in y0 as usize..y1 as usize {
        for &px in raw[y * stride + b0..y * stride + b1].as_chunks::<3>().0 {
            if ink(px) {
                hits += 1;
            }
        }
    }
    Some(hits)
}

/// The brightness of `rect`'s pixels (unsorted), for `O(N)` quantile selection.
fn levels_unsorted(image: &RgbImage, (x0, y0, x1, y1): Rect) -> Vec<f32> {
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let (b0, b1) = (x0 as usize * 3, x1 as usize * 3);
    let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
    for y in y0 as usize..y1 as usize {
        for &px in raw[y * stride + b0..y * stride + b1].as_chunks::<3>().0 {
            out.push(luminance(px));
        }
    }
    out
}

/// The level `share` of the way up `levels`, selected in linear time; 0 for none.
fn level_at(levels: &mut [f32], share: f32) -> f32 {
    if levels.is_empty() {
        return 0.0;
    }
    let at = ((levels.len() - 1) as f32 * share) as usize;
    *levels.select_nth_unstable_by(at, f32::total_cmp).1
}

/// Whether `levels` holds its ground alone, nothing drawn on it: all but a twentieth of its
/// pixels at either end lie within `PLAIN` of `bright` (the brightness of what is drawn
/// around it) of each other. A badge or a star whose colour came off (a stream dimmer or
/// paler than the game) is still drawn there: where it may be, nothing is read for "none".
fn plain_levels(levels: &mut [f32], bright: f32) -> bool {
    level_at(levels, 0.95) - level_at(levels, 0.05) <= PLAIN * bright
}

fn plain(image: &RgbImage, rect: Rect, bright: f32) -> bool {
    let mut levels = levels_unsorted(image, rect);
    plain_levels(&mut levels, bright)
}

/// How far apart a plain ground's pixels lie, as a share of the brightness around.
/// Measured on 2026-11-10 over the student fixtures: an empty favourite-item slot and a
/// locked weapon's row within 0.01, the name plate left of four stars within 0.11; a slot
/// with its item, a row with stars, 0.5 or more.
const PLAIN: f32 = 0.2;

/// How many stars of `ink` stand in a row in `area`, `pitch` window heights
/// apart, `most` at most: counted from the right one, a place at a time, while
/// the place holds a star's worth of ink. A picture beside the row (Eimi's gun
/// hangs a tag left of her weapon's stars) is never taken for one. The count
/// stands where the row shows it ends: the place past the last star holds
/// nothing `like` a star (or the row has no room for more, or none where the
/// row's right end is plain); a star there whose colour was not told would
/// count short, so then unknown.
fn stars(
    image: &RgbImage,
    area: Area,
    (ink, like): (Ink, Like),
    pitch: f32,
    most: u8,
) -> Option<u8> {
    let (x0, y0, x1, y1) = rect(image, area)?;
    let mut area_levels = levels_unsorted(image, (x0, y0, x1, y1));
    let bright = level_at(&mut area_levels, 0.95);
    let inked = |x: u32| (y0..y1).filter(|&y| ink(image.get_pixel(x, y).0)).count();
    let step = pitch * screen::unit(image.width(), image.height());
    let Some(right) = (x0..x1).rev().find(|&x| inked(x) > 0) else {
        // Where the first stars stand, at the row's right end (one star alone is too
        // little of the whole row to show).
        let first = (x1 as f32 - 2.0 * step).max(x0 as f32) as u32;
        return plain(image, (first, y0, x1, y1), bright).then_some(0);
    };
    let place = |k: u8| {
        let end = right as f32 + 1.0 - f32::from(k) * step;
        let start = end - step;
        (start >= x0 as f32).then_some((start as u32, end as u32))
    };
    let star = |k: u8| {
        place(k).is_some_and(|(start, end)| {
            let ink: usize = (start..end).map(inked).sum();
            ink as f32 >= STAR_SHARE * step * (y1 - y0) as f32
        })
    };
    let count = (0..most).take_while(|&k| star(k)).count() as u8;
    let ends = count == most
        || place(count).is_none_or(|(start, end)| {
            let alike = (start..end)
                .flat_map(|x| (y0..y1).map(move |y| (x, y)))
                .filter(|&(x, y)| like(image.get_pixel(x, y).0, bright))
                .count();
            (alike as f32) < STAR_SHARE * step * (y1 - y0) as f32
        });
    ends.then_some(count)
}

/// Whether a pixel is of a star's colour, however dim or pale it came, beside the
/// brightness of what is drawn around it: what a place holds that was not counted as a
/// star, yet may be one (a weapon's picture reaching into the row is grey, no star).
type Like = fn([u8; 3], f32) -> bool;
/// A rarity star's yellow: red well over its blue (drawn (255, 238, 0); paled to a half,
/// the blue is still under half the red).
const LIKE_STAR: Like =
    |c, bright| f32::from(c[0]) >= 0.6 * bright && f32::from(c[0]) * 0.7 >= f32::from(c[2]);
/// A weapon star's light blue: blue over its red (drawn about (150, 235, 255); paled to a
/// half, the red is still under 0.8 of the blue).
const LIKE_WEAPON_STAR: Like =
    |c, bright| f32::from(c[2]) >= 0.6 * bright && f32::from(c[2]) * 0.85 >= f32::from(c[0]);

/// The most stars a student's rarity and a unique weapon come to (the weapon's four so
/// far; five is said to be the most there will be).
const MOST_STARS: u8 = 5;

/// Rarity stars stand this far apart (window heights). Measured on
/// 2026-10-12 at 1250 high: 3, 4 and 5 stars span 77, 101 and 124 pixels.
const RARITY_PITCH: f32 = 0.0200;
/// The unique weapon's stars stand this far apart (window heights): 1 to 4
/// stars span 31, 59, 88 and 116 pixels at 1250 high.
const WEAPON_PITCH: f32 = 0.0228;
/// A place in a row of stars holds a star when its ink covers this share of
/// it. Measured on 2026-10-12: a weapon's star covers 0.28 of its place, an
/// empty place nothing, the tag beside Eimi's stars nothing of theirs.
const STAR_SHARE: f32 = 0.12;
/// "MAX" in gold covers at least this share of a skill label. Measured on
/// 2026-10-12: about 0.010 for MAX, 0 for every "Lv.N".
const GOLD_SHARE: f32 = 0.004;

/// Reads the training of the student on screen.
pub fn read(image: &RgbImage, fonts: &Fonts) -> Training {
    let skill = |i: usize| -> Option<u8> {
        let area = SKILLS[i];
        let (x0, y0, x1, y1) = rect(image, area)?;
        let gold = count(image, area, GOLD)? as f32 / ((x1 - x0) * (y1 - y0)) as f32;
        if gold >= GOLD_SHARE {
            return Some(SKILL_MAX[i]);
        }
        number(image, fonts, "skill", "Lv", area).filter(|&n| (1..SKILL_MAX[i]).contains(&n))
    };
    let weapon_level = number(image, fonts, "weapon", "Lv", WEAPON_LEVEL);
    let weapon_stars = stars(
        image,
        WEAPON_STARS,
        (WEAPON_STAR, LIKE_WEAPON_STAR),
        WEAPON_PITCH,
        MOST_STARS,
    );
    let weapon = match (weapon_level, weapon_stars) {
        (None, Some(0)) => Some(None),
        // Four stars so far; five is said to be the most there will be.
        (Some(level), Some(stars @ 1..=5)) => Some(Some(Weapon { level, stars })),
        _ => None,
    };
    let equipment = |i: usize| -> Option<Gear> {
        let tier = number(image, fonts, "tier", "T", EQUIPMENT_TIER[i])
            .filter(|&n| (1..=10).contains(&n))?;
        Some(Gear { tier })
    };
    // Not released where the row shows no badge: none of its slate, and only
    // the stat's thin text dark on it (a badge whose colour came off is a dark
    // block still, then unknown). A badge whose text does not read is unknown.
    let ability = |i: usize| -> Option<u8> {
        let (x0, y0, x1, y1) = rect(image, ABILITY[i])?;
        let slate = count(image, ABILITY[i], SLATE)?;
        if (slate as f32) < ABILITY_BADGE * ((x1 - x0) * (y1 - y0)) as f32 {
            let mut levels = levels_unsorted(image, (x0, y0, x1, y1));
            let dark = DARKER * level_at(&mut levels, 0.9);
            let share =
                levels.iter().filter(|&&level| level < dark).count() as f32 / levels.len() as f32;
            return (share < NO_BADGE).then_some(0);
        }
        text(image, fonts, "ability", ABILITY[i])?
            .strip_prefix("Lv")?
            .parse()
            .ok()
            .filter(|&n| (1..=MOST).contains(&n))
    };
    // No favorite item where its slot is plain, none of the badge's blue in
    // it; a badge whose tier does not read (a video's blur), or whose blue
    // came off, is unknown, not missing.
    let badge = rect(image, GEAR_TIER).zip(count(image, GEAR_TIER, BLUE));
    let gear = match badge {
        Some(((x0, y0, x1, y1), blue))
            if (blue as f32) < GEAR_BADGE * ((x1 - x0) * (y1 - y0)) as f32 =>
        {
            let mut slot_levels = levels_unsorted(image, (x0, y0, x1, y1));
            let bright = level_at(&mut slot_levels, 0.95);
            plain_levels(&mut slot_levels, bright).then_some(0)
        }
        Some(_) => text(image, fonts, "tier", GEAR_TIER)
            .and_then(|t| t.strip_prefix('T')?.parse().ok())
            .filter(|&n| (1..=2).contains(&n)),
        None => None,
    };
    Training {
        skills: [skill(0), skill(1), skill(2), skill(3)],
        weapon,
        equipment: [equipment(0), equipment(1), equipment(2)],
        gear,
        ability: [ability(0), ability(1), ability(2)],
        ..plate(image, fonts)
    }
}

/// What the name plate shows, which every tab of the student screen has: the
/// level, the rarity and the bond, the rest unknown.
pub fn plate(image: &RgbImage, fonts: &Fonts) -> Training {
    Training {
        level: level(image, fonts),
        rarity: stars(image, RARITY, (STAR, LIKE_STAR), RARITY_PITCH, MOST_STARS)
            .filter(|n| *n >= 1),
        bond: number(image, fonts, "bond", "", BOND),
        skills: [None; 4],
        weapon: None,
        equipment: [None; 3],
        gear: None,
        ability: [None; 3],
    }
}

/// The level on the name plate.
pub fn level(image: &RgbImage, fonts: &Fonts) -> Option<u8> {
    number(image, fonts, "level", "Lv", LEVEL)
}

/// A screen of the student screen, on any tab, whose level is labeled by eye
/// (`tests/fixtures/levels.json`): samples of the level's digits.
#[derive(Debug, Deserialize)]
pub struct LevelLabel {
    pub image: String,
    pub role: String,
    pub level: u8,
}

/// A student screen labeled by eye (`tests/fixtures/students.json`).
#[derive(Debug, Deserialize)]
pub struct Label {
    pub image: String,
    pub role: String,
    pub id: i64,
    pub level: u8,
    pub rarity: u8,
    pub bond: u8,
    pub skills: [u8; 4],
    /// `None` while the unique weapon is locked.
    pub weapon: Option<Weapon>,
    /// The tier of each equipment slot; `None` where the slot holds nothing
    /// (nothing equipped, or locked below the level that opens it), which the
    /// screen is not read for yet.
    pub equipment: [Option<u8>; 3],
    pub gear: u8,
    pub ability: [u8; 3],
}

impl Label {
    pub fn training(&self) -> Training {
        Training {
            level: Some(self.level),
            rarity: Some(self.rarity),
            bond: Some(self.bond),
            skills: self.skills.map(Some),
            weapon: Some(self.weapon),
            equipment: self.equipment.map(|slot| slot.map(|tier| Gear { tier })),
            gear: Some(self.gear),
            ability: self.ability.map(Some),
        }
    }

    /// The texts the screen shows in each style, where, for building references:
    /// the tall characters only (the "v" and "." of "Lv." are left out).
    pub fn texts(&self) -> Vec<(&'static str, Area, String)> {
        let mut out = vec![
            ("level", LEVEL, format!("Lv{}", self.level)),
            ("bond", BOND, self.bond.to_string()),
        ];
        for (i, &level) in self.skills.iter().enumerate() {
            if level < SKILL_MAX[i] {
                out.push(("skill", SKILLS[i], format!("Lv{level}")));
            }
        }
        if let Some(weapon) = self.weapon {
            out.push(("weapon", WEAPON_LEVEL, format!("Lv{}", weapon.level)));
        }
        for (i, tier) in self
            .equipment
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, (*s)?)))
        {
            out.push(("tier", EQUIPMENT_TIER[i], format!("T{tier}")));
        }
        if self.gear > 0 {
            out.push(("tier", GEAR_TIER, format!("T{}", self.gear)));
        }
        for (i, &level) in self.ability.iter().enumerate() {
            if level > 0 {
                out.push(("ability", ABILITY[i], format!("Lv{level}")));
            }
        }
        out
    }
}

/// The characters of `style` in `area`, normalized, for building references.
pub fn shapes(image: &RgbImage, name: &str, area: Area) -> Option<Vec<Vec<f32>>> {
    Some(glyph::shapes(image, rect(image, area)?, style_of(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shape inked in rows `from..to` of the glyph, at `ink`.
    fn rows(from: usize, to: usize, ink: f32) -> Vec<f32> {
        let (w, h) = glyph::GLYPH;
        (0..w * h)
            .map(|i| {
                if (from * w..to * w).contains(&i) {
                    ink
                } else {
                    0.0
                }
            })
            .collect()
    }

    /// A number's prefix needs only its last letter nearest to what it is,
    /// the letters before it there at all: a stream blurs the "L" of "Lv70"
    /// past what a digit may lie from its references, or breaks its foot off,
    /// while the digits keep to theirs. A prefix letter lost, something else
    /// where its last one stands (a speck, a piece of a digit), or a digit
    /// blurred leaves the number unread.
    #[test]
    fn a_prefix_is_told_by_its_nearest_letters_and_the_digits_strictly() {
        let refs = [('L', 0), ('v', 4), ('7', 8), ('0', 12)]
            .map(|(c, from)| (c, vec![rows(from, from + 4, 1.0)]));
        let fonts = Fonts([("weapon".to_owned(), refs.into_iter().collect())].into());
        let [l, v, seven, zero] = [0, 4, 8, 12].map(|from| rows(from, from + 4, 1.0));
        let blurred = |from| rows(from, from + 4, 0.4);
        let read = |shapes: &[Vec<f32>]| after_prefix(&fonts, "weapon", shapes, "Lv");
        let lv70 = [blurred(0), v.clone(), seven.clone(), zero.clone()];
        assert_eq!(fonts.read("weapon", &lv70), None);
        assert_eq!(read(&lv70), Some("70".to_owned()));
        let footless = [seven.clone(), v.clone(), seven.clone(), zero.clone()];
        assert_eq!(read(&footless), Some("70".to_owned()));
        let speckled = [
            l.clone(),
            blurred(12),
            v.clone(),
            seven.clone(),
            zero.clone(),
        ];
        assert_eq!(read(&speckled), None);
        assert_eq!(
            read(&[l.clone(), seven.clone(), v.clone(), zero.clone()]),
            None
        );
        assert_eq!(read(&[v.clone(), seven.clone(), zero.clone()]), None);
        assert_eq!(read(&[l, v, blurred(8), zero]), None);
    }

    #[test]
    fn touching_bond_digits_on_a_tablet_stream_are_split_and_read() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let recognizer = crate::Recognizer::load(&root.join("data")).unwrap();
        let raw = image::open(root.join("tests/fixtures/android/tablet-hoshino.png"))
            .unwrap()
            .to_rgb8();
        let image = screen::normalize(&raw).into_owned();
        let read = super::read(&image, recognizer.references(&image).1);
        assert_eq!(read.bond, Some(34));
    }
}
