//! Recognition for the 指名手配 (Bounty) Location Select screen:
//! - Detects visible location cards inside the right-hand scrollable list (`Location Select`)
//! - Identifies each location (`ハイウェイ`, `砂漠の線路`, `校舎`, `道路`, `屋敷`) via exact
//!   glyph-word matching of its top-right card title and strict sequence validation
//! - Rejects Stage Select (detected via slanted cyan `入場` buttons) and dimmed/non-bounty screens
//!
//! Coordinates are expressed in `guide::REF_WIDTH` x `guide::REF_HEIGHT` (1920x1080)
//! reference space and projected/unprojected via `guide::Viewport` and `screen::Anchor`.

use image::RgbImage;

use crate::{
    glyph::{
        bank::{Bank, Word},
        word::{self, Ink},
    },
    guide::{Area as RefArea, Viewport},
    screen::{self, Anchor},
    scrimmage,
    student::{self, Area},
    title,
};

/// Top-left title string of Bounty (指名手配) screens.
pub const TITLE: &str = "指名手配";

/// The 5 Bounty Location Select places in their fixed top-to-bottom game order.
/// Names match `view::place_name(&BountyRow::name)`.
pub const LOCATIONS: [&str; 5] = ["ハイウェイ", "砂漠の線路", "校舎", "道路", "屋敷"];

/// Observed state of a 指名手配 (Bounty) Location Select screen.
#[derive(Debug, Clone, PartialEq)]
pub struct BountySeen {
    /// Currently visible Location Select cards ordered top-to-bottom (`Anchor::Top`).
    pub cards: Vec<LocationCard>,
    /// Bottom edge of the right-hand scroll viewport in `Anchor::Top` 1920x1080 reference
    /// coordinates (`VIEWPORT_BOTTOM` on 16:9, expanded downward on taller 4:3 windows).
    pub viewport_bottom: f32,
}

/// One visible location card on the 指名手配 Location Select screen.
#[derive(Debug, Clone, PartialEq)]
pub struct LocationCard {
    /// Index into `LOCATIONS` (`0..5`).
    pub index: usize,
    /// Exact location name (e.g. `"砂漠の線路"`).
    pub name: &'static str,
    /// Visible card rectangle `(left, top, right, bottom)` in 1920x1080 reference coordinates
    /// (`Anchor::Top`), clipped to the scroll viewport.
    pub area: RefArea,
    /// Leftmost `x` coordinate of the top-right location title in 1920x1080 reference
    /// coordinates (or `TITLE_SAFE_LEFT_X` when top-clipped).
    pub title_left_x: f32,
}

/// Right-hand panel region kept by `mask_fixture` for bounty fixtures (covers the
/// `Location Select` navy header bar and the full scrollable 5-card list).
pub const RIGHT_PANEL: Area = Area {
    from_right: false,
    x: (0.875, 1.770),
    y: (0.105, 0.975),
    anchor: Anchor::Top,
};

/// Conservative left edge (`x`) of the top-right location name across all 5 cards in
/// 1920x1080 reference coordinates. Measured on 2026-12-07 live capture (`2354x1324`):
/// `ハイウェイ` starts at `1608`, `砂漠の線路` at `1609`, `校舎` at `1737`, `道路` at `1735`,
/// `屋敷` at `1735`.
pub const TITLE_SAFE_LEFT_X: f32 = 1600.0;

/// Left edge (`x`) of every Location Select card in 1920x1080 reference coordinates,
/// matching `scrimmage::ACADEMY_CARDS` and `commission::REQUEST_CARDS`.
pub const CARD_LEFT: f32 = 983.5;

/// Nominal right edge (`x`) of every Location Select card in 1920x1080 reference coordinates.
pub const CARD_RIGHT_NOMINAL: f32 = 1860.5;

/// Nominal unclipped height of a Location Select card in 1920x1080 reference coordinates,
/// measured on 2026-12-07 (`2354x1324`): Cards 0..3 measure `171..172 px` with `12..13 px` gaps.
pub const NOMINAL_CARD_H: f32 = 171.5;

/// Scroll viewport vertical bounds inside the right panel (`Anchor::Top` top / `Anchor::Bottom`
/// bottom, 1920x1080 ref px). Measured on 2026-12-07 (`2354x1324`): container top at `216`,
/// bottom fade ends at `1035..1042`.
pub const VIEWPORT_TOP: f32 = 216.0;
pub const VIEWPORT_BOTTOM: f32 = 1042.0;

/// Dark navy `Location Select 依頼選択` header bar to the left of the white
/// `エリア別学園効果` button (`x ≈ 1588..1881`). Measured navy share on 2026-12-07: `0.824`.
const HEADER_BAR: RefArea = (965.0, 125.0, 1575.0, 198.0);
const HEADER_NAVY_MIN: f32 = 0.45;

/// Pure-white right card margin free of text and illustration on all 5 location cards
/// (`x = 1830..1858` measured 100% white across the full card height).
const WHITE_MARGIN_X: (f32, f32) = (1832.0, 1854.0);

/// Title OCR search bounds relative to an unclipped card's top (`y0`) in 1920x1080 ref px.
/// Measured on 2026-12-07 across all 5 cards: title ink spans `x = 1608..1829, dy = 19..62`;
/// description starts at `dy = 77`.
const TITLE_SEARCH_X: (f32, f32) = (1520.0, 1844.0);
const TITLE_DY_MIN: f32 = 10.0;
const TITLE_DY_MAX: f32 = 70.0;
const TITLE_MIN_LEFT_X: f32 = 1560.0;

/// Acceptable vertical inter-card gap in 1920x1080 ref px (nominal `12..13 px`).
const CARD_GAP_RANGE: (f32, f32) = (5.0, 24.0);

/// Connected components smaller than this share of `unit^2` are specks (matching `title`/`schedule`).
const SPECK: f32 = 6.0 / (1250.0 * 1250.0);

/// Maximum mean per-letter distance for accepting a Location Select card title match.
/// Tight enough to reject all non-bounty cards while tolerating 1500..2370 scaling.
const MEAN_MAX: f32 = 30.0;

/// Screen areas inspected by bounty recognition (used by fixture masking tools).
pub fn areas() -> Vec<Area> {
    vec![
        title::AREA,
        RIGHT_PANEL,
        Area {
            anchor: Anchor::Bottom,
            ..RIGHT_PANEL
        },
    ]
}

/// Reads the Bounty Location Select screen from a normalized frame, first verifying that the
/// top-left title reads `"指名手配"`.
pub fn read(image: &RgbImage, glyphs: &Bank) -> Option<BountySeen> {
    if title::read_raw(image, glyphs) != Some(TITLE) {
        return None;
    }
    read_after_title(image, glyphs)
}

/// Reads the Bounty Location Select screen from a normalized frame whose top-left title has
/// already been verified as `"指名手配"`.
///
/// Returns `None` on Stage Select (slanted cyan `入場` buttons present), dimmed modal dialogs,
/// or any screen where fewer than 2 consecutive location cards can be verified via title OCR.
pub fn read_after_title(image: &RgbImage, glyphs: &Bank) -> Option<BountySeen> {
    if glyphs.index.bounties.is_empty() {
        return None;
    }
    // Stage Select inside 指名手配 displays slanted cyan `入場` buttons; never draw Location
    // Select overlays there.
    if !scrimmage::detect_stage_buttons(image).is_empty() {
        return None;
    }
    let vp = Viewport::new(image.width(), image.height())?;
    if !has_location_header(image, &vp) {
        return None;
    }

    let viewport_bottom = vp.bottom_ref_in_top(VIEWPORT_BOTTOM);
    let raw_cards = detect_card_strips(image, &vp, viewport_bottom);
    if raw_cards.is_empty() {
        return None;
    }

    // OCR each candidate card whose title band is unclipped.
    let mut matched: Vec<Option<(usize, f32)>> = Vec::with_capacity(raw_cards.len());
    for &area in &raw_cards {
        let ocr =
            extract_title_ink(image, &vp, area, viewport_bottom).and_then(|(ink, title_left_x)| {
                if title_left_x < TITLE_MIN_LEFT_X {
                    return None;
                }
                let idx = match_location_title(&ink, glyphs)?;
                Some((idx, title_left_x))
            });
        matched.push(ocr);
    }

    resolve_cards(&raw_cards, &matched).map(|cards| BountySeen {
        cards,
        viewport_bottom,
    })
}

/// Extracts `(card_area, title_ink)` for each detected location card in `image` (used by
/// `examples/build_glyphs.rs` and `examples/mask_fixture.rs` so training and inference share one
/// exact card/title extraction path).
pub fn location_title_inks(image: &RgbImage) -> Vec<(RefArea, Ink)> {
    let Some(vp) = Viewport::new(image.width(), image.height()) else {
        return Vec::new();
    };
    if !has_location_header(image, &vp) {
        return Vec::new();
    }
    let viewport_bottom = vp.bottom_ref_in_top(VIEWPORT_BOTTOM);
    detect_card_strips(image, &vp, viewport_bottom)
        .into_iter()
        .filter_map(|area| {
            let (ink, _) = extract_title_ink(image, &vp, area, viewport_bottom)?;
            Some((area, ink))
        })
        .collect()
}

/// Whether `c` is the bright neutral off-white background of a Location Select card.
#[inline]
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    r >= 215 && g >= 215 && b >= 215 && r.max(g).max(b) - r.min(g).min(b) <= 30
}

/// Whether `c` is the dark navy fill of the `Location Select` header bar.
#[inline]
fn is_header_navy([r, g, b]: [u8; 3]) -> bool {
    r < 75 && g < 100 && b >= 55 && b > r + 15
}

/// Whether `c` is the dark ink of a location card's top-right title text.
#[inline]
fn is_title_ink(c: [u8; 3]) -> bool {
    student::luminance(c) < 128.0
}

/// Projects a 1920x1080 reference area into clamped pixel coordinates `(x0, y0, x1, y1)`.
fn ref_to_px(vp: &Viewport, area: RefArea, anchor: Anchor) -> Option<(u32, u32, u32, u32)> {
    let (x0, y0, x1, y1) = vp.area(area, anchor);
    let ix0 = x0.round().clamp(0.0, vp.width as f32) as u32;
    let iy0 = y0.round().clamp(0.0, vp.height as f32) as u32;
    let ix1 = x1.round().clamp(0.0, vp.width as f32) as u32;
    let iy1 = y1.round().clamp(0.0, vp.height as f32) as u32;
    (ix0 < ix1 && iy0 < iy1).then_some((ix0, iy0, ix1, iy1))
}

/// Fraction of pixels inside pixel rectangle `(x0, y0, x1, y1)` matching `pred`.
fn area_share(
    image: &RgbImage,
    (x0, y0, x1, y1): (u32, u32, u32, u32),
    pred: fn([u8; 3]) -> bool,
) -> f32 {
    let x1 = x1.min(image.width());
    let y1 = y1.min(image.height());
    if x0 >= x1 || y0 >= y1 {
        return 0.0;
    }
    let mut hits = 0u64;
    let total = u64::from(x1 - x0) * u64::from(y1 - y0);
    for y in y0..y1 {
        for x in x0..x1 {
            if pred(image.get_pixel(x, y).0) {
                hits += 1;
            }
        }
    }
    hits as f32 / total as f32
}

fn has_location_header(image: &RgbImage, vp: &Viewport) -> bool {
    let Some(header_px) = ref_to_px(vp, HEADER_BAR, Anchor::Top) else {
        return false;
    };
    area_share(image, header_px, is_header_navy) >= HEADER_NAVY_MIN
}

/// Scans the pure-white right margin column inside the scroll viewport to locate all visible
/// white Location Select card strips ordered top-to-bottom.
fn detect_card_strips(image: &RgbImage, vp: &Viewport, viewport_bottom: f32) -> Vec<RefArea> {
    let Some((mx0, my0, mx1, my1)) = ref_to_px(
        vp,
        (
            WHITE_MARGIN_X.0,
            VIEWPORT_TOP,
            WHITE_MARGIN_X.1,
            viewport_bottom,
        ),
        Anchor::Top,
    ) else {
        return Vec::new();
    };
    let strip_w = (mx1 - mx0) as f32;
    let mut white_rows = Vec::with_capacity((my1 - my0) as usize);
    for y in my0..my1 {
        let mut hits = 0u32;
        for x in mx0..mx1 {
            if is_card_white(image.get_pixel(x, y).0) {
                hits += 1;
            }
        }
        white_rows.push(hits as f32 >= strip_w * 0.75);
    }

    let mut cards = Vec::new();
    for (run_top, run_bot) in word::runs(white_rows) {
        let py0 = my0 + run_top as u32;
        let py1 = my0 + run_bot as u32 + 1;
        let (_, top) = vp.unproject((0.0, py0 as f32), Anchor::Top);
        let (_, bottom) = vp.unproject((0.0, py1 as f32), Anchor::Top);
        let h = bottom - top;
        if !(25.0..=195.0).contains(&h) {
            continue;
        }

        // Verify right half is white card background and left half contains artwork (not blank).
        let right_check = (1540.0, top + 6.0, 1850.0, (bottom - 4.0).max(top + 7.0));
        let Some(right_px) = ref_to_px(vp, right_check, Anchor::Top) else {
            continue;
        };
        if area_share(image, right_px, is_card_white) < 0.55 {
            continue;
        }
        let left_check = (995.0, top + 6.0, 1340.0, (bottom - 6.0).max(top + 7.0));
        if let Some(left_px) = ref_to_px(vp, left_check, Anchor::Top)
            && area_share(image, left_px, is_card_white) > 0.65
        {
            continue;
        }

        // Refine right edge from the pure-white margin outward.
        let right = refine_card_right(image, vp, top, bottom).unwrap_or(CARD_RIGHT_NOMINAL);
        if !(1840.0..=1880.0).contains(&right) {
            continue;
        }
        cards.push((CARD_LEFT, top, right, bottom));
    }
    cards
}

fn refine_card_right(image: &RgbImage, vp: &Viewport, top: f32, bottom: f32) -> Option<f32> {
    let (rx_start, py0, rx_end, py1) =
        ref_to_px(vp, (1835.0, top + 4.0, 1885.0, bottom - 4.0), Anchor::Top)?;
    let probe_y = u32::midpoint(py0, py1).min(image.height().saturating_sub(1));
    let mut right_px = rx_start;
    while right_px + 1 < rx_end && is_card_white(image.get_pixel(right_px + 1, probe_y).0) {
        right_px += 1;
    }
    let (ref_right, _) = vp.unproject((right_px as f32 + 1.0, 0.0), Anchor::Top);
    Some(ref_right)
}

/// Extracts the dark ink of a candidate card's top-right title text and returns `(ink, title_left_x)`
/// in 1920x1080 reference coordinates, or `None` if the title band is clipped or empty.
fn extract_title_ink(
    image: &RgbImage,
    vp: &Viewport,
    card: RefArea,
    viewport_bottom: f32,
) -> Option<(Ink, f32)> {
    let (_, top, _, bottom) = card;
    let h = bottom - top;
    if h < 58.0 {
        return None;
    }
    // When clipped at the top of the scroll viewport, anchor the title band off the unclipped
    // bottom edge using `NOMINAL_CARD_H`; if the title's top itself was clipped off, return None.
    let top_clipped = top <= VIEWPORT_TOP + 4.0 && bottom < viewport_bottom - 4.0;
    let true_top = if top_clipped {
        bottom - NOMINAL_CARD_H
    } else {
        top
    };
    if true_top + 16.0 < top {
        return None;
    }
    let y0 = (true_top + TITLE_DY_MIN).max(top + 2.0);
    let y1 = (true_top + TITLE_DY_MAX).min(bottom - 1.0);
    if y1 - y0 < 36.0 {
        return None;
    }

    let rect = ref_to_px(
        vp,
        (TITLE_SEARCH_X.0, y0, TITLE_SEARCH_X.1, y1),
        Anchor::Top,
    )?;
    let u = screen::unit(image.width(), image.height());
    let speck = (SPECK * u * u).round().max(1.0) as usize;
    let ink = Ink::parts(image, rect, is_title_ink, speck);
    let (left, right, top_b, bottom_b) = ink.bounds()?;
    // Reject tiny noise or implausibly narrow/tall blobs before word matching.
    let bw = (right - left) as f32 / vp.scale;
    let bh = (bottom_b - top_b) as f32 / vp.scale;
    if !(28.0..=58.0).contains(&bh) || !(65.0..=260.0).contains(&bw) {
        return None;
    }
    let (title_left_x, _) = vp.unproject((rect.0 as f32 + left as f32, 0.0), Anchor::Top);
    Some((ink, title_left_x))
}

/// Matches an extracted title `ink` against `glyphs.index.bounties`, returning the location index
/// (`0..5`) when the nearest word lies within `MEAN_MAX`.
fn match_location_title(ink: &Ink, glyphs: &Bank) -> Option<usize> {
    let none = std::collections::BTreeMap::new();
    let named: &Word = word::nearest(
        ink,
        &glyphs.index.bounties,
        &glyphs.tiles,
        &none,
        f32::INFINITY,
    )?;
    let (mean, _) = word::compare(ink, named, &glyphs.tiles, &none)?;
    let idx = usize::try_from(named.id).ok()?;
    (idx < LOCATIONS.len() && mean <= MEAN_MAX).then_some(idx)
}

/// Pure sequence validator: accepts only screens with at least 2 OCR-verified location cards in
/// strictly consecutive `LOCATIONS` order (`idx, idx + 1, ...`) with valid inter-card gaps.
///
/// A single top-clipped card directly above the first verified card (`top <= VIEWPORT_TOP + 6.0`
/// with exact inter-card gap and `first_loc >= 1`) is resolved deterministically as
/// `LOCATIONS[first_loc - 1]` so scrolling `ハイウェイ` smoothly off the top stays stable.
fn resolve_cards(raw_cards: &[RefArea], ocr: &[Option<(usize, f32)>]) -> Option<Vec<LocationCard>> {
    if raw_cards.len() != ocr.len() || raw_cards.len() < 2 {
        return None;
    }

    // Find the longest strictly consecutive OCR-verified run with valid inter-card gaps.
    let mut best_run: Option<(usize, usize)> = None; // (start_i, end_i inclusive)
    let mut i = 0;
    while i < raw_cards.len() {
        let Some((mut prev_loc, _)) = ocr[i] else {
            i += 1;
            continue;
        };
        let start = i;
        let mut end = i;
        while end + 1 < raw_cards.len() {
            let gap = raw_cards[end + 1].1 - raw_cards[end].3;
            let gap_ok = (CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap);
            if let Some((next_loc, _)) = ocr[end + 1]
                && gap_ok
                && next_loc == prev_loc + 1
            {
                prev_loc = next_loc;
                end += 1;
            } else {
                break;
            }
        }
        let len = end - start + 1;
        if len >= 2 && best_run.is_none_or(|(bs, be)| len > be - bs + 1) {
            best_run = Some((start, end));
        }
        i = end + 1;
    }

    let (start, end) = best_run?;
    let mut resolved = Vec::with_capacity(end - start + 2);

    // Deterministically include one top-clipped predecessor directly above the verified run.
    if start == 1
        && ocr[0].is_none()
        && let Some((first_loc, _)) = ocr[1]
        && first_loc >= 1
    {
        let top_card = raw_cards[0];
        let gap = raw_cards[1].1 - top_card.3;
        let top_clipped = top_card.1 <= VIEWPORT_TOP + 6.0;
        if top_clipped && (CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap) {
            let loc = first_loc - 1;
            resolved.push(LocationCard {
                index: loc,
                name: LOCATIONS[loc],
                area: top_card,
                title_left_x: TITLE_SAFE_LEFT_X,
            });
        }
    }

    for idx in start..=end {
        let (loc, title_left_x) = ocr[idx]?;
        resolved.push(LocationCard {
            index: loc,
            name: LOCATIONS[loc],
            area: raw_cards[idx],
            title_left_x,
        });
    }

    (!resolved.is_empty()).then_some(resolved)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{Rgb, imageops};

    use super::*;
    use crate::{
        Recognizer,
        guide::{self, Mark, Role},
        kinds::SchoolMaterials,
        quantity::Count,
        screen,
        work::{BountyRow, HeldCell},
    };

    fn fixtures_dir() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
    }

    fn open_norm(rel: &str) -> RgbImage {
        let raw = image::open(fixtures_dir().join(rel))
            .unwrap_or_else(|e| panic!("fixture {rel} opens: {e}"))
            .to_rgb8();
        screen::normalize(&raw).into_owned()
    }

    /// Synthesizes a scroll-bottom Location Select frame at 1920x1080 from `shimeitehai.png` by
    /// shifting the scroll viewport contents upward by `shift_y` px and extending Card 4 (`屋敷`)
    /// to full `172 px` height using Card 3's lower white body so `ハイウェイ` is clipped at the
    /// top while `砂漠の線路`, `校舎`, `道路`, and `屋敷` sit full-height inside the viewport.
    fn compose_scroll_bottom_1080p(raw_fixture: &RgbImage, shift_y: u32) -> RgbImage {
        let base = imageops::resize(raw_fixture, 1920, 1080, imageops::FilterType::Triangle);
        let mut out = base.clone();
        let vp_top = 216u32;
        let vp_bot = 1034u32;
        // Shift viewport rows upward by `shift_y`.
        for y in vp_top..vp_bot {
            let src_y = y + shift_y;
            if src_y < 1031 {
                for x in 968..1872 {
                    out.put_pixel(x, y, *base.get_pixel(x, src_y));
                }
            } else {
                // Fill newly revealed lower portion of Card 4 (`屋敷`) from Card 3 (`y=784..955`)
                // at matching relative `dy`, then container background below Card 4.
                let card4_top = 968u32.saturating_sub(shift_y);
                let dy = y.saturating_sub(card4_top);
                for x in 968..1872 {
                    if dy < 172 {
                        let sample_y = (784 + dy).min(954);
                        out.put_pixel(x, y, *base.get_pixel(x, sample_y));
                    } else {
                        out.put_pixel(x, y, *base.get_pixel(x, 224));
                    }
                }
            }
        }
        out
    }

    /// Builds a 1920x1080 Bounty Stage Select test frame by combining the authentic top-left
    /// `"指名手配 ?"` header from `shimeitehai.png` with authentic stage rows (slanted cyan `入場`
    /// buttons) from `titles/gakuen-koryukai-stages.png`.
    fn compose_stage_select_1080p() -> RgbImage {
        let bounty_raw = image::open(fixtures_dir().join("titles/shimeitehai.png"))
            .expect("shimeitehai fixture opens")
            .to_rgb8();
        let stages_raw = image::open(fixtures_dir().join("titles/gakuen-koryukai-stages.png"))
            .expect("gakuen-koryukai-stages fixture opens")
            .to_rgb8();
        let mut frame = imageops::resize(&bounty_raw, 1920, 1080, imageops::FilterType::Triangle);
        let stages = imageops::resize(&stages_raw, 1920, 1080, imageops::FilterType::Triangle);
        for y in 110..1050 {
            for x in 940..1920 {
                frame.put_pixel(x, y, *stages.get_pixel(x, y));
            }
        }
        frame
    }

    /// Embeds a 16:9 image inside a taller surface (e.g. 4:3 `1280x960` / `1600x1200` /
    /// `1920x1440` or 16:10 `1920x1200`) matching Blue Archive's `Anchor::Top` top bar and
    /// `Anchor::Top` right-hand Location Select panel placement.
    fn place_on_canvas(src_16x9: &RgbImage, target_w: u32, target_h: u32) -> RgbImage {
        let vp = Viewport::new(target_w, target_h).expect("valid target viewport");
        let drawn_w = ((vp.unit * (16.0 / 9.0)).round() as u32).min(target_w);
        let drawn_h = (vp.unit.round() as u32).min(target_h);
        let scaled = imageops::resize(src_16x9, drawn_w, drawn_h, imageops::FilterType::Triangle);
        let ox = (target_w - drawn_w) / 2;
        let mut canvas = RgbImage::from_pixel(target_w, target_h, Rgb([18, 28, 44]));
        for y in 0..drawn_h.min(target_h) {
            for x in 0..drawn_w {
                if ox + x < target_w {
                    canvas.put_pixel(ox + x, y, *scaled.get_pixel(x, y));
                }
            }
        }
        canvas
    }

    fn realistic_bounties(rec: &Recognizer) -> Vec<BountyRow> {
        let mut held = std::collections::HashMap::new();
        let mut counts_cycle = [
            Count::Exact(2380),
            Count::Exact(1619),
            Count::Exact(397),
            Count::Exact(148),
            Count::Exact(1863),
            Count::Exact(758),
            Count::Exact(80),
            Count::Exact(30),
            Count::Exact(689),
            Count::Exact(65),
            Count::Exact(20),
            Count::Exact(0),
            Count::Thousands(15),
        ];
        // Populate items deterministically from work_rows skeleton so every bounty has real
        // icons, needs, and a mix of Short/Fair/Enough/0/thousands counts.
        let skeleton = rec.work_rows(&[], &[], None).bounties;
        let mut idx = 0usize;
        for row in &skeleton {
            for tiers in &row.ooparts {
                for cell in tiers.iter().flatten() {
                    held.insert(cell.id, counts_cycle[idx % counts_cycle.len()]);
                    idx += 1;
                }
            }
            for sc in &row.schools {
                for cell in sc.bd.iter().chain(&sc.notes).flatten() {
                    counts_cycle[idx % counts_cycle.len()] = match idx % 7 {
                        0 => Count::Exact(0),
                        1 => Count::Exact(14),
                        2 => Count::Exact(45),
                        3 => Count::Exact(92),
                        4 => Count::Exact(1024),
                        5 => Count::Exact(2380),
                        _ => Count::Thousands(12),
                    };
                    held.insert(cell.id, counts_cycle[idx % counts_cycle.len()]);
                    idx += 1;
                }
            }
        }
        let rows: Vec<crate::Row> = held
            .into_iter()
            .map(|(id, count)| crate::Row {
                id,
                name: String::new(),
                icon: String::new(),
                tier: None,
                count,
                rarity: None,
                eleph: false,
            })
            .collect();
        rec.work_rows(&rows, &[], None).bounties
    }

    /// Builds a bounty dataset exercising unread (`None`), `0`, 4-digit (`9,999`), thousands
    /// (`125K`), and Short/Fair/Enough tones across all 5 locations.
    fn edge_case_bounties(rec: &Recognizer) -> Vec<BountyRow> {
        let mut bounties = rec.work_rows(&[], &[], None).bounties;
        let pattern: [Option<Count>; 4] = [
            None,
            Some(Count::Exact(0)),
            Some(Count::Exact(9_999)),
            Some(Count::Thousands(125)),
        ];
        let alt: [Option<Count>; 4] = [
            Some(Count::Exact(0)),
            Some(Count::Exact(35)),
            None,
            Some(Count::Exact(9_876)),
        ];
        for (bi, row) in bounties.iter_mut().enumerate() {
            for (oi, tiers) in row.ooparts.iter_mut().enumerate() {
                for (t, slot) in tiers.iter_mut().enumerate() {
                    if let Some(cell) = slot {
                        cell.held = if (bi + oi) % 2 == 0 {
                            pattern[t]
                        } else {
                            alt[t]
                        };
                    }
                }
            }
            for (si, sc) in row.schools.iter_mut().enumerate() {
                for t in 0..4 {
                    if let Some(cell) = &mut sc.bd[t] {
                        cell.held = if (bi + si) % 2 == 0 {
                            pattern[t]
                        } else {
                            alt[t]
                        };
                    }
                    if let Some(cell) = &mut sc.notes[t] {
                        cell.held = if (bi + si) % 2 == 0 {
                            alt[t]
                        } else {
                            pattern[t]
                        };
                    }
                }
            }
        }
        // Keep one synthetic row with a None need to cover neutral known value rendering too.
        if let Some(first) = bounties.first_mut()
            && let Some(cell) = first.ooparts.first_mut().and_then(|o| o[0].as_mut())
        {
            *cell = HeldCell {
                held: Some(Count::Exact(42)),
                need: None,
                ..cell.clone()
            };
        }
        let _ = std::hint::black_box(SchoolMaterials {
            name: String::new(),
            icon: String::new(),
            bd: Default::default(),
            notes: Default::default(),
        });
        bounties
    }

    #[cfg(windows)]
    fn composite_windows(base: &RgbImage, marks: Vec<Mark>) -> crate::live::OverlayComposition {
        use crate::live::{CaptureSource, GameWindowState, LiveObservation};
        use crate::overlay::OverlayState;

        let state = OverlayState::new(true);
        state.set_marks(marks);
        let obs = LiveObservation {
            window: GameWindowState {
                found: true,
                source: Some(CaptureSource::Window),
                ..Default::default()
            },
            ..Default::default()
        };
        state.compositor().composite(base, &obs)
    }

    #[cfg(windows)]
    fn count_changed_ref(base: &RgbImage, comp: &RgbImage, area: RefArea) -> usize {
        let vp = Viewport::new(base.width(), base.height()).expect("valid viewport");
        let (x0, y0, x1, y1) = ref_to_px(&vp, area, Anchor::Top).expect("valid area");
        let mut changed = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if base.get_pixel(x, y) != comp.get_pixel(x, y) {
                    changed += 1;
                }
            }
        }
        changed
    }

    #[test]
    fn resolve_cards_accepts_consecutive_verified_sequence_and_top_clipped_predecessor() {
        let cards = vec![
            (983.5, 218.0, 1860.5, 282.0),
            (983.5, 294.5, 1860.5, 466.0),
            (983.5, 478.5, 1860.5, 650.0),
            (983.5, 662.5, 1860.5, 834.0),
            (983.5, 846.5, 1860.5, 1018.0),
        ];
        let ocr = vec![
            None,
            Some((1, 1609.0)),
            Some((2, 1737.0)),
            Some((3, 1735.0)),
            Some((4, 1735.0)),
        ];
        let resolved = resolve_cards(&cards, &ocr).expect("valid scrolled sequence");
        let names: Vec<&str> = resolved.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            vec!["ハイウェイ", "砂漠の線路", "校舎", "道路", "屋敷"]
        );
        assert_eq!(resolved[0].title_left_x, TITLE_SAFE_LEFT_X);
        assert_eq!(resolved[1].title_left_x, 1609.0);
    }

    #[test]
    fn resolve_cards_rejects_non_consecutive_or_single_match() {
        let cards = vec![(983.5, 233.0, 1860.5, 404.5), (983.5, 417.0, 1860.5, 588.5)];
        assert_eq!(resolve_cards(&cards, &[Some((0, 1608.0)), None]), None);
        assert_eq!(
            resolve_cards(&cards, &[Some((0, 1608.0)), Some((2, 1737.0))]),
            None
        );
        let far = vec![(983.5, 233.0, 1860.5, 404.5), (983.5, 480.0, 1860.5, 651.5)];
        assert_eq!(
            resolve_cards(&far, &[Some((0, 1608.0)), Some((1, 1609.0))]),
            None
        );
    }

    #[test]
    fn real_bounty_fixture_detects_all_five_locations_across_resolutions_and_aspects() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/shimeitehai.png"))
            .expect("shimeitehai fixture opens")
            .to_rgb8();

        // Native size and every normalized width Aoi reads at.
        for width in [2354u32, 2222, 2100, 1920, 1760, 1600, 1550, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h =
                    ((raw.height() as f32) * (width as f32 / raw.width() as f32)).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled);
            let seen = rec
                .read_bounty(&norm)
                .unwrap_or_else(|| panic!("shimeitehai at width {width} must read as bounty"));
            let names: Vec<&str> = seen.cards.iter().map(|c| c.name).collect();
            assert_eq!(
                names,
                LOCATIONS.to_vec(),
                "width {width} must identify all 5 visible location cards"
            );
            for card in &seen.cards {
                assert!(
                    card.title_left_x >= 1600.0,
                    "width {width} card {} title_left_x={} must stay >= 1600",
                    card.name,
                    card.title_left_x
                );
            }
        }

        // 4:3 (1280x960, 1600x1200, 1920x1440) and 16:10 (1920x1200) aspect ratios.
        for (w, h) in [(1280, 960), (1600, 1200), (1920, 1200), (1920, 1440)] {
            let canvas = place_on_canvas(&raw, w, h);
            let norm = screen::normalize(&canvas);
            let seen = rec
                .read_bounty(&norm)
                .unwrap_or_else(|| panic!("shimeitehai on {w}x{h} must read as bounty"));
            let names: Vec<&str> = seen.cards.iter().map(|c| c.name).collect();
            assert_eq!(names, LOCATIONS.to_vec(), "{w}x{h} cards");
        }
    }

    #[test]
    fn scroll_bottom_and_mid_scroll_identify_full_yashiki_and_clipped_highway() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/shimeitehai.png"))
            .expect("shimeitehai fixture opens")
            .to_rgb8();

        // Scroll bottom (shift_y = 122): ハイウェイ clipped to ~66 px at top, 屋敷 full 172 px at bottom.
        let bottom = compose_scroll_bottom_1080p(&raw, 122);
        let seen_bottom = rec
            .read_bounty(&bottom)
            .expect("scroll-bottom frame must read as bounty");
        let names: Vec<&str> = seen_bottom.cards.iter().map(|c| c.name).collect();
        assert_eq!(names, LOCATIONS.to_vec());
        let yashiki = seen_bottom
            .cards
            .iter()
            .find(|c| c.name == "屋敷")
            .expect("屋敷 present");
        assert!(
            yashiki.area.3 - yashiki.area.1 >= 160.0,
            "屋敷 must be full height at scroll bottom: {:?}",
            yashiki.area
        );

        let bounties = realistic_bounties(&rec);
        let marks = guide::for_bounty(&seen_bottom, &bounties);
        // At scroll bottom, 砂漠の線路, 校舎, 道路, 屋敷 (4 full cards) get tables; clipped
        // 66 px ハイウェイ sliver is omitted so nothing overflows outside its card.
        assert_eq!(
            marks.len(),
            4,
            "scroll bottom emits tables for the 4 full-height cards (砂漠の線路..屋敷)"
        );

        // Mid-scroll (shift_y = 45): ハイウェイ still has ~140 px visible -> 4-row table (112 px)
        // fits cleanly inside its visible clipped card!
        let mid = compose_scroll_bottom_1080p(&raw, 45);
        let seen_mid = rec
            .read_bounty(&mid)
            .expect("mid-scroll frame must read as bounty");
        let mid_marks = guide::for_bounty(&seen_mid, &bounties);
        assert!(
            mid_marks.len() >= 4,
            "mid-scroll emits tables for every card with enough room, got {}",
            mid_marks.len()
        );
    }

    #[test]
    fn stage_select_dimmed_modal_and_other_screens_never_read_as_bounty() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");

        let stage_select = compose_stage_select_1080p();
        assert_eq!(
            rec.read_bounty(&stage_select),
            None,
            "Bounty Stage Select (slanted cyan 入場 buttons) must never emit Location Select marks"
        );

        let bounty_norm = open_norm("titles/shimeitehai.png");
        let dimmed = RgbImage::from_fn(bounty_norm.width(), bounty_norm.height(), |x, y| {
            let [r, g, b] = bounty_norm.get_pixel(x, y).0;
            Rgb([r / 2, g / 2, b / 2])
        });
        assert_eq!(
            rec.read_bounty(&dimmed),
            None,
            "dimmed modal over Location Select must return None"
        );

        for rel in [
            "titles/gakuen-koryukai.png",
            "titles/gakuen-koryukai-stages.png",
            "titles/tokubetsu.png",
            "titles/tokubetsu-stages.png",
            "titles/ninmu-normal.png",
            "titles/shop-normal.png",
            "shops/shimeitehai.png",
            "other/home.png",
            "other/momotalk.png",
            "other/event-stages.png",
        ] {
            let norm = open_norm(rel);
            assert_eq!(
                rec.read_bounty(&norm),
                None,
                "non-bounty screen {rel} must return None"
            );
        }
    }

    #[cfg(windows)]
    fn assert_titles_untouched(
        base: &RgbImage,
        comp: &RgbImage,
        cards: &[LocationCard],
        ctx: &str,
    ) {
        for card in cards {
            let title_box = (
                card.title_left_x - 4.0,
                card.area.1 + 14.0,
                1840.0,
                card.area.1 + 68.0,
            );
            assert_eq!(
                count_changed_ref(base, comp, title_box),
                0,
                "{ctx}: card {} top-right title must NEVER be overlapped",
                card.name
            );
        }
    }

    #[cfg(windows)]
    fn maybe_dump_png(img: &RgbImage, name: &str) {
        if let Some(dir) = std::env::var_os("AOI_DUMP_BOUNTY_PNG_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("dump dir creates");
            img.save(dir.join(name)).expect("bounty PNG saves");
        }
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_bounty_overlay_renders_scroll_top_and_edge_counts_cleanly() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/shimeitehai.png"))
            .expect("shimeitehai fixture opens")
            .to_rgb8();
        let bounties = realistic_bounties(&rec);
        let edge_bounties = edge_case_bounties(&rec);

        let seen_top = rec
            .read_bounty(&screen::normalize(&raw))
            .expect("scroll top reads");
        let marks_top = guide::for_bounty(&seen_top, &bounties);
        assert_eq!(marks_top.len(), 4);
        let comp_top = composite_windows(&raw, marks_top);
        assert!(comp_top.overlay_active);
        for card in &seen_top.cards[..4] {
            let table_region = (
                card.area.0 + 10.0,
                card.area.3 - 110.0,
                1580.0,
                card.area.3 - 8.0,
            );
            assert!(count_changed_ref(&raw, &comp_top.image, table_region) > 5_000);
        }
        assert_titles_untouched(&raw, &comp_top.image, &seen_top.cards[..4], "scroll_top");
        assert_eq!(
            count_changed_ref(&raw, &comp_top.image, seen_top.cards[4].area),
            0
        );
        for pair in seen_top.cards[..4].windows(2) {
            let (gy0, gy1) = (pair[0].area.3 + 2.0, pair[1].area.1 - 2.0);
            if gy1 > gy0 + 1.0 {
                assert_eq!(
                    count_changed_ref(&raw, &comp_top.image, (983.5, gy0, 1860.5, gy1)),
                    0
                );
            }
        }
        maybe_dump_png(&comp_top.image, "bounty_scroll_top_2354x1324.png");

        let base_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let seen_1080 = rec.read_bounty(&base_1080).expect("1080p reads");
        let comp_edge =
            composite_windows(&base_1080, guide::for_bounty(&seen_1080, &edge_bounties));
        assert!(comp_edge.overlay_active);
        assert_titles_untouched(
            &base_1080,
            &comp_edge.image,
            &seen_1080.cards[..4],
            "edge_counts",
        );
        maybe_dump_png(&comp_edge.image, "bounty_edge_counts_1920x1080.png");
        let _ = Role::Recommend;
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_bounty_overlay_renders_scroll_bottom_aspects_and_skips_stage_select() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/shimeitehai.png"))
            .expect("shimeitehai fixture opens")
            .to_rgb8();
        let bounties = realistic_bounties(&rec);

        let bottom = compose_scroll_bottom_1080p(&raw, 122);
        let seen_bottom = rec.read_bounty(&bottom).expect("scroll bottom reads");
        let marks_bottom = guide::for_bounty(&seen_bottom, &bounties);
        assert_eq!(marks_bottom.len(), 4);
        let comp_bottom = composite_windows(&bottom, marks_bottom);
        assert!(comp_bottom.overlay_active);
        let yashiki = seen_bottom.cards.last().expect("屋敷 card");
        assert_eq!(yashiki.name, "屋敷");
        assert!(
            count_changed_ref(
                &bottom,
                &comp_bottom.image,
                (
                    yashiki.area.0 + 10.0,
                    yashiki.area.3 - 135.0,
                    1580.0,
                    yashiki.area.3 - 8.0,
                ),
            ) > 5_000
        );
        assert_titles_untouched(
            &bottom,
            &comp_bottom.image,
            &seen_bottom.cards[1..],
            "scroll_bottom",
        );
        maybe_dump_png(&comp_bottom.image, "bounty_scroll_bottom_1920x1080.png");

        let canvas_4x3 = place_on_canvas(&raw, 1600, 1200);
        let seen_4x3 = rec
            .read_bounty(&screen::normalize(&canvas_4x3))
            .expect("4:3 reads");
        let aspect_comp = composite_windows(&canvas_4x3, guide::for_bounty(&seen_4x3, &bounties));
        assert!(aspect_comp.overlay_active);
        assert_titles_untouched(&canvas_4x3, &aspect_comp.image, &seen_4x3.cards[..4], "4x3");
        maybe_dump_png(&aspect_comp.image, "bounty_aspect_4x3_1600x1200.png");

        let base_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let seen_1080 = rec.read_bounty(&base_1080).expect("1080p reads");
        let small_720 = imageops::resize(&raw, 1280, 720, imageops::FilterType::Triangle);
        let hd_comp = composite_windows(&small_720, guide::for_bounty(&seen_1080, &bounties));
        assert!(hd_comp.overlay_active);
        assert_titles_untouched(&small_720, &hd_comp.image, &seen_1080.cards[..4], "720p");
        maybe_dump_png(&hd_comp.image, "bounty_small_1280x720.png");

        let stage_select = compose_stage_select_1080p();
        assert_eq!(rec.read_bounty(&stage_select), None);
        let comp_stage = composite_windows(&stage_select, Vec::new());
        assert!(!comp_stage.overlay_active);
        assert_eq!(comp_stage.image, stage_select);
        maybe_dump_png(&comp_stage.image, "bounty_stage_select_none_1920x1080.png");
    }
}
