//! Recognition for the 学園交流会 (Scrimmage) screens:
//! - Academy Select (トリニティ, ゲヘナ, ミレニアム cards)
//! - Stage List (stage rows A-D with slanted cyan `入場` buttons)
//! - Remaining scrimmage ticket counter (`保有チケット X/Y` pill at top-left)
//!
//! Coordinates are expressed in `guide::REF_WIDTH` x `guide::REF_HEIGHT` (1920x1080)
//! reference space and projected/unprojected via `guide::Viewport` and `screen::Anchor`.

use image::{
    RgbImage,
    imageops::{self, FilterType},
};

use crate::{
    glyph::{self, Blob, Fonts, bank::Bank},
    guide::{Area as RefArea, Viewport},
    screen::{self, Anchor},
    student::{self, Area},
    title,
};

/// Top-left title string of Scrimmage screens.
pub const TITLE: &str = "学園交流会";

/// Observed state of a 学園交流会 (Scrimmage) screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrimmageSeen {
    /// Which scrimmage sub-screen is currently displayed.
    pub screen: ScrimmageScreen,
    /// Remaining scrimmage tickets read from the top-left `保有チケット X/Y` pill,
    /// or `None` when unreadable.
    pub tickets: Option<u32>,
}

/// Sub-screen inside 学園交流会 (Scrimmage).
#[derive(Debug, Clone, PartialEq)]
pub enum ScrimmageScreen {
    /// Academy Select screen showing the 3 school cards (トリニティ, ゲヘナ, ミレニアム)
    /// in 1920x1080 reference coordinates `(left, top, right, bottom)`.
    AcademySelect { cards: [RefArea; 3] },
    /// Stage List screen after choosing an academy, with the highest-difficulty (Stage D /
    /// bottom-most visible) `入場` button rectangle in 1920x1080 reference coordinates
    /// `(left, top, right, bottom)`.
    StageList { enter_button: RefArea },
}

/// Top-left slanted white ticket pill (`保有チケット 0/6`), measured on 2026-12-06 from
/// `title-gakuen-koryukai-2370.png` (2370x1333): raw `(82, 152)-(495, 225)` -> in units
/// `x: (0.062, 0.371)`, `y: (0.114, 0.169)`.
pub const TICKET_PILL: Area = Area {
    from_right: false,
    x: (0.065, 0.368),
    y: (0.118, 0.165),
    anchor: Anchor::Top,
};

/// Numeric `X/Y` portion inside `TICKET_PILL` (right of `保有チケット`), measured on
/// `title-gakuen-koryukai-2370.png`: `0/6` spans raw `(398, 175)-(454, 203)` -> in units
/// `x: (0.299, 0.341)`, `y: (0.131, 0.152)`. Expanded horizontally to hold 2-digit counts
/// (`12/6`, `10/10`) while staying clear of the `ト` at `x <= 0.277` and pill borders.
pub const TICKET_COUNT: Area = Area {
    from_right: false,
    x: (0.286, 0.366),
    y: (0.123, 0.161),
    anchor: Anchor::Top,
};

/// White header strip containing `保有チケット X/Y` inside the left academy info card on
/// Scrimmage Stage List screens (below the academy name and above the academy illustration),
/// measured on 2026-12-07 across live Trinity/Gehenna/Millennium captures (2354x1324 -> 1920x1080):
/// `保有チケット` ends at `x = 374` (`0.346`), `0/6` spans `x = 399..443, y = 283..305`.
pub const STAGE_TICKET_PILL: Area = Area {
    from_right: false,
    x: (0.140, 0.560),
    y: (0.250, 0.296),
    anchor: Anchor::Middle,
};

/// Numeric `X/Y` portion inside `STAGE_TICKET_PILL` on Scrimmage Stage List screens,
/// expanded horizontally for 2-digit counts (`12/6`, `10/10`) while staying clear of `ト`
/// (`x <= 0.346`) and vertical borders (`y = 283..305` in 1080p -> `0.262..0.282`).
pub const STAGE_TICKET_COUNT: Area = Area {
    from_right: false,
    x: (0.356, 0.455),
    y: (0.252, 0.294),
    anchor: Anchor::Middle,
};

/// Right-hand panel region kept by `mask_fixture` for scrimmage fixtures (covers the
/// `Academy Select` navy header bar, all 3 academy cards, and stage list rows A-D).
pub const RIGHT_PANEL: Area = Area {
    from_right: false,
    x: (0.875, 1.770),
    y: (0.105, 0.960),
    anchor: Anchor::Top,
};

/// Reference 1920x1080 rectangles of the 3 Academy Select school cards, measured directly
/// on `title-gakuen-koryukai-2370.png` (2370x1333 -> 1920x1080):
/// 0 = トリニティ, 1 = ゲヘナ, 2 = ミレニアム (matching `stages.json` / `work::school_rows`).
pub const ACADEMY_CARDS: [RefArea; 3] = [
    (983.5, 231.7, 1860.9, 380.0),
    (983.5, 392.9, 1860.9, 541.2),
    (983.5, 555.0, 1860.9, 702.4),
];

/// Reference 1920x1080 rectangle of the dark navy `Academy Select 学園選び` header bar,
/// measured on `title-gakuen-koryukai-2370.png`: `(957.6, 117.5)-(1918.4, 202.6)`.
const HEADER_BAR: RefArea = (965.0, 125.0, 1910.0, 198.0);

/// Italic slant compensation for Academy Select's `X/Y` ticket digits (`tan(12.5 deg) ≈ 0.22`).
/// Measured on `title-gakuen-koryukai-2370.png`: `0` shifts 6.5 px across 28 px height (0.232).
const TICKET_SKEW: f32 = 0.22;

/// Stage List's `X/Y` ticket counter inside the left card is upright sans-serif (`skew = 0.0`).
const STAGE_TICKET_SKEW: f32 = 0.0;

/// Minimum share of bright neutral pill background pixels inside `TICKET_PILL`.
const PILL_WHITE_MIN: f32 = 0.40;

/// Minimum ratio of dark navy pixels inside `HEADER_BAR` on Academy Select.
const HEADER_NAVY_MIN: f32 = 0.40;

/// Search and geometric validation bounds for slanted sky-cyan `入場` stage buttons in
/// 1920x1080 reference coordinates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StageButtonBounds {
    pub x_min: f32,
    pub x_max: f32,
    pub y_min: f32,
    pub y_max: f32,
    pub min_w: f32,
    pub max_w: f32,
    pub min_h: f32,
    pub max_h: f32,
    pub aspect_min: f32,
    pub aspect_max: f32,
    /// Vertical anchor of the right-hand stage list panel (`Anchor::Top` for Scrimmage,
    /// Special Commission, and Bounty whose stage list stretches to the bottom on 4:3;
    /// `Anchor::Middle` for Mission).
    pub anchor: Anchor,
}

/// Stage List right-side `入場` button bounds for Scrimmage and Special Commission screens.
/// Measured across live Scrimmage (`x = 1589..1760`, `w = 160`, `h = 94`), live Special
/// Commission (`x = 1590..1761`, `w = 160`, `h = 94`), and `event-stages.png`
/// (`x = 1605..1780`, `w = 160`, `h = 117.5`). Keeping `x_max = 1800` stays inside the
/// stage-row card and clear of cyan screen backgrounds outside the panel (`x >= 1798`).
const STAGE_BTN_BOUNDS: StageButtonBounds = StageButtonBounds {
    x_min: 1530.0,
    x_max: 1800.0,
    y_min: 190.0,
    y_max: 1040.0,
    min_w: 120.0,
    max_w: 205.0,
    min_h: 55.0,
    max_h: 145.0,
    aspect_min: 1.15,
    aspect_max: 2.60,
    anchor: Anchor::Top,
};

const STAGE_BTN_FILL_MIN: f32 = 0.45;
const STAGE_ROW_WHITE_MIN: f32 = 0.45;
/// Maximum allowed internal horizontal gap inside a `入場` button for dark kanji strokes
/// (measured max internal gap across live captures: 30 px in 1920x1080).
const STAGE_BTN_MAX_TEXT_GAP: f32 = 38.0;
/// Maximum allowed width discrepancy between a button's top and bottom bands (1920x1080 px).
/// Real slanted parallelogram `入場` buttons agree within ~2 px across both bands.
const STAGE_BTN_BAND_WIDTH_DIFF_MAX: f32 = 20.0;

/// Screen areas inspected by scrimmage recognition (used by fixture masking tools).
pub fn areas() -> Vec<Area> {
    vec![
        title::AREA,
        TICKET_PILL,
        STAGE_TICKET_PILL,
        RIGHT_PANEL,
        Area {
            anchor: Anchor::Bottom,
            ..RIGHT_PANEL
        },
    ]
}

/// Reads the Scrimmage sub-screen and ticket count from a normalized frame, first verifying
/// that the top-left title reads `"学園交流会"`.
pub fn read(image: &RgbImage, glyphs: &Bank, fonts: &Fonts) -> Option<ScrimmageSeen> {
    if title::read_raw(image, glyphs) != Some(TITLE) {
        return None;
    }
    read_after_title(image, fonts)
}

/// Reads the Scrimmage sub-screen and ticket count from a normalized frame whose top-left
/// title has already been verified as `"学園交流会"`.
pub fn read_after_title(image: &RgbImage, fonts: &Fonts) -> Option<ScrimmageSeen> {
    let buttons = detect_stage_buttons(image);
    if let Some(&enter_button) = buttons.last() {
        // Stage List displays `保有チケット X/Y` inside the left academy card; fall back to
        // the floating top-left pill only if the left card counter is absent.
        let tickets = read_tickets_at(
            image,
            fonts,
            STAGE_TICKET_PILL,
            STAGE_TICKET_COUNT,
            STAGE_TICKET_SKEW,
        )
        .or_else(|| read_tickets_at(image, fonts, TICKET_PILL, TICKET_COUNT, TICKET_SKEW));
        return Some(ScrimmageSeen {
            screen: ScrimmageScreen::StageList { enter_button },
            tickets,
        });
    }
    let cards = detect_academy_cards(image)?;
    let tickets = read_tickets_at(image, fonts, TICKET_PILL, TICKET_COUNT, TICKET_SKEW);
    Some(ScrimmageSeen {
        screen: ScrimmageScreen::AcademySelect { cards },
        tickets,
    })
}

/// Luminance of an RGB pixel (Rec. 601).
#[inline]
fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

/// Whether `c` is the bright neutral off-white background of the `保有チケット` pill or a
/// stage/academy white card.
#[inline]
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    r >= 215 && g >= 215 && b >= 215 && r.max(g).max(b) - r.min(g).min(b) <= 30
}

/// Whether `c` is the dark ink of the ticket counter (`0/6`). Slightly stricter than card
/// text so anti-aliased edges between italic `0`, `/`, and `6` never merge at 1600p/1500p.
#[inline]
fn is_ticket_ink(c: [u8; 3]) -> bool {
    luma(c) < 115.0
}

/// Whether `c` is the dark ink of card label text.
#[inline]
fn is_dark_ink(c: [u8; 3]) -> bool {
    luma(c) < 130.0
}

/// Whether `c` is the dark navy fill of the `Academy Select` header bar.
#[inline]
fn is_header_navy([r, g, b]: [u8; 3]) -> bool {
    r < 75 && g < 100 && b >= 55 && b > r + 15
}

/// Whether `c` is the bright sky-cyan fill of a Blue Archive `入場` stage button.
/// Measured on `event-stages.png`: `(116..135, 191..225, 218..253)`.
#[inline]
fn is_enter_cyan([r, g, b]: [u8; 3]) -> bool {
    b >= 195 && g >= 170 && r <= 175 && b.saturating_sub(r) >= 50
}

/// Reads the remaining ticket count `X` from the `保有チケット X/Y` counter (supporting both
/// Academy Select's top-left floating pill and Stage List's left-card header strip).
///
/// Returns `None` if neither counter is visible or if any digit / the `/` separator cannot be
/// matched with high confidence (never guesses).
pub fn read_tickets(image: &RgbImage, fonts: &Fonts) -> Option<u32> {
    read_tickets_at(image, fonts, TICKET_PILL, TICKET_COUNT, TICKET_SKEW).or_else(|| {
        read_tickets_at(
            image,
            fonts,
            STAGE_TICKET_PILL,
            STAGE_TICKET_COUNT,
            STAGE_TICKET_SKEW,
        )
    })
}

/// Reads the `X/Y` remaining ticket count from a specific `(pill_area, count_area)` region
/// with italic deskew `skew`.
fn read_tickets_at(
    image: &RgbImage,
    fonts: &Fonts,
    pill_area: Area,
    count_area: Area,
    skew: f32,
) -> Option<u32> {
    let pill = student::rect(image, pill_area)?;
    if area_share(image, pill, is_card_white) < PILL_WHITE_MIN {
        return None;
    }
    let rect = student::rect(image, count_area)?;
    let (mask, width, height) = glyph::mask(image, rect, is_ticket_ink, skew);
    if let Some(remaining) = parse_ticket_mask(mask, width, height, fonts, skew) {
        return Some(remaining);
    }
    let drawn_w = screen::drawn_width(image);
    let min_bank = screen::WIDTHS[screen::WIDTHS.len() - 1] as f32;
    if drawn_w < min_bank {
        let scale = min_bank / drawn_w;
        let crop = imageops::crop_imm(image, rect.0, rect.1, rect.2 - rect.0, rect.3 - rect.1);
        let up_w = ((rect.2 - rect.0) as f32 * scale).round().max(1.0) as u32;
        let up_h = ((rect.3 - rect.1) as f32 * scale).round().max(1.0) as u32;
        let up = imageops::resize(&*crop, up_w, up_h, FilterType::CatmullRom);
        let (mask, width, height) = glyph::mask(&up, (0, 0, up_w, up_h), is_ticket_ink, skew);
        return parse_ticket_mask(mask, width, height, fonts, skew);
    }
    None
}

fn parse_ticket_mask(
    mask: Vec<bool>,
    width: usize,
    height: usize,
    fonts: &Fonts,
    skew: f32,
) -> Option<u32> {
    let (mut blobs, on) = glyph::blobs(mask, width, height, false);
    // Drop blobs touching the top/bottom edge (pill borders) or tiny specks.
    blobs.retain(|b| b.top > 0 && b.bottom + 1 < height as u32);
    let tallest = blobs.iter().map(Blob::height).max().unwrap_or(0);
    if tallest < 8 {
        return None;
    }
    let min_h = (tallest as f32 * 0.60).round() as u32;
    let max_w = (tallest as f32 * 1.35).ceil() as u32;
    blobs.retain(|b| b.height() >= min_h && (b.right - b.left + 1) <= max_w);
    if blobs.len() < 3 {
        return None;
    }

    // Classify each blob: try the upright `digits` font first (which matches 0-9 and
    // rejects `/`), then identify the single diagonal `/` slash, and only for non-slash
    // blobs fall back to secondary digit banks if `digits` was borderline.
    let mut slash_idx = None;
    let mut digits: Vec<Option<char>> = Vec::with_capacity(blobs.len());
    for (idx, blob) in blobs.iter().enumerate() {
        let shape = glyph::normalized(&on, width, height, blob);
        let ch = if let Some(d) = fonts.character_among("digits", &shape, |c| c.is_ascii_digit()) {
            Some(d)
        } else if is_slash_blob(&on, width, blob) {
            if slash_idx.is_some() {
                return None;
            }
            slash_idx = Some(idx);
            None
        } else if skew > 0.0 {
            fonts.character_among("level", &shape, |c| c.is_ascii_digit())
        } else {
            ["bond", "price", "bar"]
                .into_iter()
                .find_map(|style| fonts.character_among(style, &shape, |c| c.is_ascii_digit()))
        };
        digits.push(ch);
    }

    let slash = slash_idx?;
    if slash == 0 || slash + 1 >= digits.len() {
        return None;
    }
    // Every blob before `/` must be a recognized digit (remaining tickets), and every blob
    // after `/` must be a recognized digit (daily max tickets >= 1).
    let left_str: String = digits[..slash].iter().copied().collect::<Option<_>>()?;
    let right_str: String = digits[slash + 1..].iter().copied().collect::<Option<_>>()?;
    let remaining: u32 = left_str.parse().ok()?;
    let max_tickets: u32 = right_str.parse().ok()?;
    ((1..=99).contains(&max_tickets) && remaining <= 99).then_some(remaining)
}

/// Whether `blob` in the deskewed ink mask `on` has the steep top-right to bottom-left
/// diagonal geometry and low fill density of a `/` slash.
fn is_slash_blob(on: &[bool], width: usize, blob: &Blob) -> bool {
    let bw = (blob.right - blob.left + 1) as f32;
    let bh = blob.height() as f32;
    if bh < 8.0 || bw < 3.0 {
        return false;
    }
    let mid_y = blob.top + blob.height() / 2;
    let (mut top_x_sum, mut top_n) = (0.0f32, 0u32);
    let (mut bot_x_sum, mut bot_n) = (0.0f32, 0u32);
    let mut total = 0u32;
    for y in blob.top..=blob.bottom {
        for x in blob.left..=blob.right {
            if on[y as usize * width + x as usize] {
                total += 1;
                if y < mid_y {
                    top_x_sum += x as f32;
                    top_n += 1;
                } else {
                    bot_x_sum += x as f32;
                    bot_n += 1;
                }
            }
        }
    }
    if top_n == 0 || bot_n == 0 {
        return false;
    }
    let top_cx = top_x_sum / top_n as f32;
    let bot_cx = bot_x_sum / bot_n as f32;
    let fill = total as f32 / (bw * bh);
    // Even after deskewing by TICKET_SKEW, `/` leans right at top by >= 20% of its height
    // and stays a thin single stroke (fill <= 0.45).
    (top_cx - bot_cx) >= bh * 0.18 && fill <= 0.45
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

/// Projects a 1920x1080 reference area into clamped pixel coordinates `(x0, y0, x1, y1)`.
fn ref_to_px(vp: &Viewport, area: RefArea, anchor: Anchor) -> Option<(u32, u32, u32, u32)> {
    let (x0, y0, x1, y1) = vp.area(area, anchor);
    let ix0 = x0.round().clamp(0.0, vp.width as f32) as u32;
    let iy0 = y0.round().clamp(0.0, vp.height as f32) as u32;
    let ix1 = x1.round().clamp(0.0, vp.width as f32) as u32;
    let iy1 = y1.round().clamp(0.0, vp.height as f32) as u32;
    (ix0 < ix1 && iy0 < iy1).then_some((ix0, iy0, ix1, iy1))
}

/// Verifies the Academy Select layout and returns the 3 school card rectangles in 1920x1080
/// reference coordinates (`[トリニティ, ゲヘナ, ミレニアム]`).
pub fn detect_academy_cards(image: &RgbImage) -> Option<[RefArea; 3]> {
    let vp = Viewport::new(image.width(), image.height())?;
    let header_px = ref_to_px(&vp, HEADER_BAR, Anchor::Top)?;
    if area_share(image, header_px, is_header_navy) < HEADER_NAVY_MIN {
        return None;
    }

    // Verify all 3 white cards on their right text halves and check inter-card gaps + empty
    // panel below Card 2 so other screens (5-card Bounty or 4-row Stage List) cannot match.
    let mut refined = ACADEMY_CARDS;
    for (idx, card) in ACADEMY_CARDS.iter().enumerate() {
        let right_half = (1530.0, card.1 + 10.0, 1850.0, card.3 - 10.0);
        let px = ref_to_px(&vp, right_half, Anchor::Top)?;
        let white = area_share(image, px, is_card_white);
        let dark = area_share(image, px, is_dark_ink);
        if white < 0.60 || !(0.015..=0.35).contains(&dark) {
            return None;
        }
        // Refine top/bottom/right edges dynamically from the white card strip at x=1580..1840.
        if let Some((top, bottom, right)) = refine_card_bounds(image, &vp, *card) {
            refined[idx] = (card.0, top, right, bottom);
        }
    }

    // Verify separated gaps between cards 0-1 and 1-2.
    for gap_y in [(382.0, 391.0), (543.0, 553.0)] {
        if let Some(gap_px) = ref_to_px(&vp, (1530.0, gap_y.0, 1850.0, gap_y.1), Anchor::Top)
            && area_share(image, gap_px, is_card_white) > 0.35
        {
            return None;
        }
    }

    // Verify there is no 4th white card immediately below Card 2.
    if let Some(below_px) = ref_to_px(&vp, (1530.0, 725.0, 1850.0, 855.0), Anchor::Top)
        && area_share(image, below_px, is_card_white) > 0.45
    {
        return None;
    }

    Some(refined)
}

/// Refines a white Academy Select card's `(top, bottom, right)` in 1920x1080 reference
/// coordinates by walking outward from the pure-white strip (`x: 1475..1525`, between the
/// illustration and the school name) so dark text inside the card never interrupts the scan
/// and adjacent cards across the 13px inter-card gap can never be merged.
fn refine_card_bounds(
    image: &RgbImage,
    vp: &Viewport,
    nominal: RefArea,
) -> Option<(f32, f32, f32)> {
    let search_y0 = (nominal.1 - 12.0).max(0.0);
    let search_y1 = (nominal.3 + 12.0).min(1080.0);
    let (left, top, right, bottom) =
        ref_to_px(vp, (1475.0, search_y0, 1525.0, search_y1), Anchor::Top)?;
    let (_, mid_y_f) = vp.point((0.0, f32::midpoint(nominal.1, nominal.3)), Anchor::Top);
    let mid_y = (mid_y_f.round() as u32).clamp(top, bottom.saturating_sub(1));
    let row_w = (right - left) as f32;
    let is_white_row = |y: u32| -> bool {
        let mut white = 0u32;
        for x in left..right {
            if is_card_white(image.get_pixel(x, y).0) {
                white += 1;
            }
        }
        white as f32 >= row_w * 0.80
    };
    if !is_white_row(mid_y) {
        return None;
    }
    let mut top_px = mid_y;
    while top_px > top && is_white_row(top_px - 1) {
        top_px -= 1;
    }
    let mut bot_px = mid_y;
    while bot_px + 1 < bottom && is_white_row(bot_px + 1) {
        bot_px += 1;
    }
    if bot_px <= top_px + 10 {
        return None;
    }
    let (rx_start, _, rx_end, _) =
        ref_to_px(vp, (1835.0, nominal.1, 1885.0, nominal.3), Anchor::Top)?;
    let probe_y = (top_px + 10).min(bot_px);
    let mut right_px = rx_start;
    while right_px + 1 < rx_end && is_card_white(image.get_pixel(right_px + 1, probe_y).0) {
        right_px += 1;
    }

    let (_, ref_top) = vp.unproject((0.0, top_px as f32), Anchor::Top);
    let (ref_right, ref_bottom) =
        vp.unproject((right_px as f32 + 1.0, bot_px as f32 + 1.0), Anchor::Top);
    let h = ref_bottom - ref_top;
    if !(110.0..=185.0).contains(&h) {
        return None;
    }
    Some((ref_top, ref_bottom, ref_right))
}

/// Dynamically detects slanted sky-cyan `入場` buttons in the right-hand stage list panel,
/// returning their 1920x1080 reference rectangles ordered top-to-bottom.
///
/// Each returned rectangle `(mid_left, top, mid_right, bottom)` uses the horizontal midpoint
/// of the slanted edges so `Mark::Frame` with `Shape::Slanted` aligns flush with the button.
pub fn detect_stage_buttons(image: &RgbImage) -> Vec<RefArea> {
    let Some(vp) = Viewport::new(image.width(), image.height()) else {
        return Vec::new();
    };
    detect_stage_buttons_in(image, &vp, STAGE_BTN_BOUNDS)
}

/// Shared slanted sky-cyan `入場` button detector parameterized by `bounds` so Scrimmage,
/// Special Commission, and Mission screens share one exact span-scanning and validation path.
pub(crate) fn detect_stage_buttons_in(
    image: &RgbImage,
    vp: &Viewport,
    bounds: StageButtonBounds,
) -> Vec<RefArea> {
    let y_max = if bounds.anchor == Anchor::Top {
        vp.bottom_ref_in_top(bounds.y_max)
    } else {
        bounds.y_max
    };
    let Some((sx0, sy0, sx1, sy1)) = ref_to_px(
        vp,
        (bounds.x_min, bounds.y_min, bounds.x_max, y_max),
        bounds.anchor,
    ) else {
        return Vec::new();
    };

    let min_span_px = (bounds.min_w * vp.scale).round() as u32;
    let min_cyan_row_px = (60.0 * vp.scale).round().max(12.0) as u32;
    let max_text_gap_px = (STAGE_BTN_MAX_TEXT_GAP * vp.scale).round().max(6.0) as u32;

    // For each row, find the longest cyan span allowing narrow dark-ink gaps for the `入場`
    // text, while breaking immediately on card-white pixels so a span can never bridge across
    // the white card margin into a cyan background outside the stage panel.
    let mut row_spans: Vec<Option<(u32, u32)>> = Vec::with_capacity((sy1 - sy0) as usize);
    for y in sy0..sy1 {
        let mut best: Option<(u32, u32, u32)> = None; // (start, end, cyan_pixels)
        let mut cur_start: Option<u32> = None;
        let mut cur_end = 0u32;
        let mut cur_cyan = 0u32;
        let mut gap = 0u32;
        for x in sx0..sx1 {
            let px = image.get_pixel(x, y).0;
            if is_enter_cyan(px) {
                if cur_start.is_none() {
                    cur_start = Some(x);
                    cur_cyan = 0;
                }
                cur_end = x;
                cur_cyan += 1;
                gap = 0;
            } else if cur_start.is_some() {
                if is_card_white(px) {
                    if let Some(st) = cur_start
                        && best.is_none_or(|b| cur_cyan > b.2)
                    {
                        best = Some((st, cur_end, cur_cyan));
                    }
                    cur_start = None;
                } else {
                    gap += 1;
                    if gap > max_text_gap_px {
                        if let Some(st) = cur_start
                            && best.is_none_or(|b| cur_cyan > b.2)
                        {
                            best = Some((st, cur_end, cur_cyan));
                        }
                        cur_start = None;
                    }
                }
            }
        }
        if let Some(st) = cur_start
            && best.is_none_or(|b| cur_cyan > b.2)
        {
            best = Some((st, cur_end, cur_cyan));
        }
        let accepted = best.and_then(|(st, en, count)| {
            let span_w = en.saturating_sub(st) + 1;
            (span_w >= min_span_px && count >= min_cyan_row_px).then_some((st, en))
        });
        row_spans.push(accepted);
    }

    // Group contiguous matching rows into candidate buttons.
    let mut buttons = Vec::new();
    let mut run_start: Option<usize> = None;
    for idx in 0..=row_spans.len() {
        let active = idx < row_spans.len() && row_spans[idx].is_some();
        match (active, run_start) {
            (true, None) => run_start = Some(idx),
            (false, Some(st)) => {
                if let Some(area) =
                    validate_stage_button(image, vp, sy0, &row_spans[st..idx], st, bounds)
                {
                    buttons.push(area);
                }
                run_start = None;
            }
            _ => {}
        }
    }
    buttons
}

/// Validates a contiguous vertical run of cyan spans as a real `入場` button and returns its
/// 1920x1080 slanted-midpoint bounding box.
fn validate_stage_button(
    image: &RgbImage,
    vp: &Viewport,
    sy0: u32,
    spans: &[Option<(u32, u32)>],
    offset: usize,
    bounds: StageButtonBounds,
) -> Option<RefArea> {
    let py0 = sy0 + offset as u32;
    let py1 = py0 + spans.len() as u32;
    let ref_h = spans.len() as f32 / vp.scale;
    if !(bounds.min_h..=bounds.max_h).contains(&ref_h) {
        return None;
    }

    // Measure horizontal edges from the clean top and bottom bands (12%..26% and 74%..88%)
    // away from rounded corners and centered `入場` text.
    let n = spans.len();
    let top_band = &spans[(n * 12 / 100)..(n * 26 / 100).max(n * 12 / 100 + 1)];
    let bot_band = &spans[(n * 74 / 100)..(n * 88 / 100).max(n * 74 / 100 + 1)];
    let (top_l, top_r) = median_span(top_band)?;
    let (bot_l, bot_r) = median_span(bot_band)?;

    // Reject asymmetric shapes whose top and bottom widths diverge (e.g. partial background bleed).
    let top_w = (top_r - top_l + 1.0) / vp.scale;
    let bot_w = (bot_r - bot_l + 1.0) / vp.scale;
    if (top_w - bot_w).abs() > STAGE_BTN_BAND_WIDTH_DIFF_MAX {
        return None;
    }

    let mid_l = f32::midpoint(top_l, bot_l);
    let mid_r = f32::midpoint(top_r, bot_r) + 1.0;
    let ref_w = (mid_r - mid_l) / vp.scale;
    if !(bounds.min_w..=bounds.max_w).contains(&ref_w) {
        return None;
    }
    let aspect = ref_w / ref_h;
    if !(bounds.aspect_min..=bounds.aspect_max).contains(&aspect) {
        return None;
    }

    // Verify cyan fill share across the bounding rectangle.
    let bbox_l = top_l.min(bot_l).floor().max(0.0) as u32;
    let bbox_r = (top_r.max(bot_r).ceil() as u32 + 1).min(image.width());
    if area_share(image, (bbox_l, py0, bbox_r, py1), is_enter_cyan) < STAGE_BTN_FILL_MIN {
        return None;
    }

    // Verify the button sits on a light stage-row card (white/light-grey pixels to its left).
    let row_l = (mid_l - 115.0 * vp.scale).max(0.0) as u32;
    let row_r = (mid_l - 16.0 * vp.scale).max(0.0) as u32;
    let pad_y = (10.0 * vp.scale).round() as u32;
    if row_l < row_r
        && py0 + pad_y < py1.saturating_sub(pad_y)
        && area_share(
            image,
            (row_l, py0 + pad_y, row_r, py1 - pad_y),
            is_card_white,
        ) < STAGE_ROW_WHITE_MIN
    {
        return None;
    }

    let (left, top) = vp.unproject((mid_l, py0 as f32), bounds.anchor);
    let (right, bottom) = vp.unproject((mid_r, py1 as f32), bounds.anchor);
    Some((left, top, right, bottom))
}

fn median_span(band: &[Option<(u32, u32)>]) -> Option<(f32, f32)> {
    let mut lefts: Vec<u32> = band.iter().flatten().map(|&(l, _)| l).collect();
    let mut rights: Vec<u32> = band.iter().flatten().map(|&(_, r)| r).collect();
    if lefts.is_empty() {
        return None;
    }
    lefts.sort_unstable();
    rights.sort_unstable();
    let mid = lefts.len() / 2;
    Some((lefts[mid] as f32, rights[mid] as f32))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::imageops;

    use super::*;
    use crate::{
        Recognizer,
        guide::{self, Mark, Role, Shape},
        screen,
        work::SchoolRow,
    };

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

    fn fixtures_dir() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
    }

    fn open_norm(rel: &str) -> RgbImage {
        let raw = image::open(fixtures_dir().join(rel))
            .unwrap_or_else(|e| panic!("fixture {rel} opens: {e}"))
            .to_rgb8();
        screen::normalize(&raw).into_owned()
    }

    fn sample_schools() -> Vec<SchoolRow> {
        // 0: Trinity, 1: Gehenna (first/recommended), 2: Millennium.
        vec![
            SchoolRow {
                exp: 50_000,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 7.5,
                share: 0.35,
                first: false,
            },
            SchoolRow {
                exp: 19_900,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 2.985,
                share: 0.35,
                first: true,
            },
            SchoolRow {
                exp: 80_000,
                about: true,
                rate: 1.5,
                exp_each: 10_000,
                students: 12.0,
                share: 0.30,
                first: false,
            },
        ]
    }

    /// Replaces the numerator digit (`0`) of `0/6` in a normalized 1920x1080 scrimmage image
    /// with a copy of the denominator digit (`6`) from the same pill, producing an authentic
    /// `6/6` ticket counter in memory.
    fn edit_tickets_to_six(base_1080p: &RgbImage) -> RgbImage {
        assert_eq!(base_1080p.dimensions(), (1920, 1080));
        let mut edited = base_1080p.clone();
        // Measured on 1920x1080 normalized `gakuen-koryukai.png`:
        // `0` spans x=320..340, `/` spans x=340..353, `6` spans x=353..372, y=139..168.
        let src_x0 = 352u32;
        let dst_x0 = 319u32;
        let copy_w = 21u32;
        for y in 138..169 {
            for dx in 0..copy_w {
                let px = *base_1080p.get_pixel(src_x0 + dx, y);
                edited.put_pixel(dst_x0 + dx, y, px);
            }
        }
        edited
    }

    /// Builds a 1920x1080 Scrimmage Stage List test frame by combining the authentic top bar
    /// and ticket pill from `gakuen-koryukai.png` with 4 authentic stage rows (including
    /// slanted cyan `入場` buttons) from `other/event-stages.png`.
    fn compose_stage_list_1080p(gakuen_1080p: &RgbImage) -> RgbImage {
        let mut frame = gakuen_1080p.clone();
        let event_raw = image::open(fixtures_dir().join("other/event-stages.png"))
            .expect("event-stages opens")
            .to_rgb8();
        let event_1080p = imageops::resize(&event_raw, 1920, 1080, imageops::FilterType::Triangle);
        // Copy 4 complete stage rows (rows 1..4 of event-stages: y=350..1020) onto the right panel
        // starting at y=220 so stages A, B, C, D sit cleanly inside the right panel.
        let src_y0 = 350u32;
        let dst_y0 = 220u32;
        let copy_h = 670u32;
        for dy in 0..copy_h {
            for x in 960..1880 {
                let px = *event_1080p.get_pixel(x, src_y0 + dy);
                frame.put_pixel(x, dst_y0 + dy, px);
            }
        }
        frame
    }

    #[test]
    fn real_gakuen_koryukai_fixture_detects_academy_select_and_zero_tickets_across_widths() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/gakuen-koryukai.png"))
            .expect("gakuen-koryukai fixture opens")
            .to_rgb8();
        for width in [2370u32, 1920, 1760, 1600, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled).into_owned();
            let seen = rec
                .read_scrimmage(&norm)
                .unwrap_or_else(|| panic!("gakuen-koryukai should detect at width {width}"));
            assert_eq!(
                seen.tickets,
                Some(0),
                "gakuen-koryukai 0/6 ticket counter should read Some(0) at width {width}"
            );
            let ScrimmageScreen::AcademySelect { cards } = seen.screen else {
                panic!(
                    "expected AcademySelect at width {width}, got {:?}",
                    seen.screen
                );
            };
            for (i, (got, expected)) in cards.iter().zip(ACADEMY_CARDS.iter()).enumerate() {
                assert!(
                    (got.0 - expected.0).abs() <= 3.0
                        && (got.1 - expected.1).abs() <= 3.0
                        && (got.2 - expected.2).abs() <= 3.0
                        && (got.3 - expected.3).abs() <= 3.0,
                    "width {width} card {i} bounds drift: got {got:?}, expected {expected:?}"
                );
            }
            assert!(
                cards[0].3 < cards[1].1 && cards[1].3 < cards[2].1,
                "academy cards must be vertically separated at width {width}: {cards:?}"
            );
        }
    }

    #[cfg(windows)]
    fn count_changed_pixels(
        a: &RgbImage,
        b: &RgbImage,
        (left, top, right, bottom): (u32, u32, u32, u32),
    ) -> usize {
        (top..=bottom)
            .flat_map(|y| (left..=right).map(move |x| (x, y)))
            .filter(|&(x, y)| a.get_pixel(x, y) != b.get_pixel(x, y))
            .count()
    }

    #[cfg(windows)]
    fn assert_academy_select_composited(
        with_six: &RgbImage,
        comp: &crate::live::OverlayComposition,
        cards: &[RefArea; 3],
    ) {
        assert!(comp.overlay_active, "Direct2D overlay compositing active");
        assert_eq!(
            comp.overlay_meta
                .as_ref()
                .and_then(|m| m.get("renderer"))
                .and_then(|v| v.as_str()),
            Some("direct2d")
        );
        for (idx, card) in cards.iter().enumerate() {
            let plate_box = (
                (card.0 + 12.0).round() as u32,
                (card.3 - 54.0).round() as u32,
                (card.0 + 135.0).round() as u32,
                (card.3 - 10.0).round() as u32,
            );
            let changed_bl = count_changed_pixels(&comp.image, with_six, plate_box);
            assert!(
                changed_bl > 400,
                "school {idx} card bottom-left should show Direct2D plate pixels, changed={changed_bl}"
            );

            let mid_x = (card.0 + 215.0).round() as u32;
            let mid_y = f32::midpoint(card.1, card.3).round() as u32;
            let changed_mid = count_changed_pixels(
                &comp.image,
                with_six,
                (mid_x - 20, mid_y - 10, mid_x + 20, mid_y + 10),
            );
            assert_eq!(
                changed_mid, 0,
                "school {idx} center-left illustration must stay clean, changed={changed_mid}"
            );

            let name_box = (
                1560u32,
                (card.1 + 18.0).round() as u32,
                1835u32,
                (card.3 - 18.0).round() as u32,
            );
            assert_eq!(
                count_changed_pixels(&comp.image, with_six, name_box),
                0,
                "school {idx} right-hand school name region must remain unobstructed"
            );
        }
        let red_on_right_border = |card: RefArea| -> usize {
            let bx = card.2.round() as u32;
            let top = (card.1 + 12.0) as u32;
            let bottom = (card.3 - 12.0) as u32;
            (top..bottom)
                .filter(|&y| {
                    let [r, g, b] = comp.image.get_pixel(bx, y).0;
                    r > 180 && r > g.saturating_add(60) && r > b.saturating_add(60)
                })
                .count()
        };
        assert!(
            red_on_right_border(cards[1]) > 50,
            "recommended school card 1 must have urgent red frame pixels"
        );
        assert_eq!(
            red_on_right_border(cards[0]),
            0,
            "non-recommended card 0 must not have urgent red frame"
        );
        assert_eq!(
            red_on_right_border(cards[2]),
            0,
            "non-recommended card 2 must not have urgent red frame"
        );
    }

    #[test]
    fn academy_select_with_tickets_reads_six_and_emits_three_plates_plus_urgent_frame() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/gakuen-koryukai.png");
        let with_six = edit_tickets_to_six(&base);
        let seen = rec
            .read_scrimmage(&with_six)
            .expect("AcademySelect detects with 6/6 tickets");
        assert_eq!(seen.tickets, Some(6), "edited 6/6 pill reads Some(6)");

        let schools = sample_schools();
        let marks = guide::for_scrimmage(&seen, &schools);
        assert_eq!(
            marks.len(),
            4,
            "6/6 AcademySelect must emit 3 plates + 1 urgent frame"
        );
        let plates: Vec<(&str, Role)> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::Plate { text, role, .. } => Some((text.as_str(), *role)),
                _ => None,
            })
            .collect();
        assert_eq!(
            plates,
            vec![
                ("7.5人分", Role::Neutral),
                ("2.9人分", Role::Urgent),
                ("12.0人分", Role::Neutral),
            ],
            "plates must match Work tab truncated n人分 formatting and priority role"
        );
        let frames: Vec<_> = marks
            .iter()
            .filter(|m| {
                matches!(
                    m,
                    Mark::Frame {
                        role: Role::Urgent,
                        shape: Shape::Rounded,
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(
            frames.len(),
            1,
            "exactly one urgent frame on recommended school"
        );

        #[cfg(windows)]
        {
            let comp = composite_windows(&with_six, marks);
            let ScrimmageScreen::AcademySelect { cards } = seen.screen else {
                unreachable!()
            };
            assert_academy_select_composited(&with_six, &comp, &cards);
        }
    }

    #[test]
    fn academy_select_zero_tickets_shows_three_plates_and_no_urgent_frame() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/gakuen-koryukai.png");
        let seen = rec
            .read_scrimmage(&base)
            .expect("AcademySelect detects on real 0/6 fixture");
        assert_eq!(seen.tickets, Some(0));

        let marks = guide::for_scrimmage(&seen, &sample_schools());
        assert_eq!(
            marks.len(),
            3,
            "0/6 AcademySelect must emit only the 3 plates"
        );
        assert!(
            marks.iter().all(|m| matches!(m, Mark::Plate { .. })),
            "0/6 AcademySelect must emit NO urgent red frame"
        );

        #[cfg(windows)]
        {
            let comp = composite_windows(&base, marks);
            assert!(comp.overlay_active);
            let ScrimmageScreen::AcademySelect { cards } = seen.screen else {
                unreachable!()
            };
            let bx = cards[1].2.round() as u32;
            let y0 = (cards[1].1 + 12.0) as u32;
            let y1 = (cards[1].3 - 12.0) as u32;
            let changed_border = (y0..y1)
                .filter(|&y| comp.image.get_pixel(bx, y) != base.get_pixel(bx, y))
                .count();
            assert_eq!(
                changed_border, 0,
                "0/6 AcademySelect must not draw any frame on Card 1 border"
            );
        }
    }

    #[test]
    fn stage_list_detects_stage_d_enter_button_and_gates_urgent_frame_on_tickets() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/gakuen-koryukai.png");

        // 0/6 Stage List -> detected as StageList, but NO urgent red frame.
        let stage_zero = compose_stage_list_1080p(&base);
        let seen_zero = rec
            .read_scrimmage(&stage_zero)
            .expect("StageList detects with 0/6");
        assert_eq!(seen_zero.tickets, Some(0));
        assert!(
            matches!(seen_zero.screen, ScrimmageScreen::StageList { .. }),
            "expected StageList, got {:?}",
            seen_zero.screen
        );
        assert_eq!(
            guide::for_scrimmage(&seen_zero, &sample_schools()),
            Vec::new(),
            "0/6 StageList must NOT highlight Stage D"
        );

        // 6/6 Stage List -> highlights bottom-most (Stage D) `入場` button with Urgent Slanted frame.
        let stage_six = compose_stage_list_1080p(&edit_tickets_to_six(&base));
        let seen_six = rec
            .read_scrimmage(&stage_six)
            .expect("StageList detects with 6/6");
        assert_eq!(seen_six.tickets, Some(6));
        let ScrimmageScreen::StageList { enter_button } = seen_six.screen else {
            panic!("expected StageList, got {:?}", seen_six.screen);
        };
        // Bottom-most of the 4 rows copied from event-stages sits in the lower half of the panel.
        assert!(
            enter_button.1 > 700.0 && enter_button.0 > 1550.0 && enter_button.2 < 1850.0,
            "Stage D button should be the bottom-most cyan button: {enter_button:?}"
        );
        let marks = guide::for_scrimmage(&seen_six, &sample_schools());
        assert_eq!(marks.len(), 1);
        assert!(matches!(
            marks[0],
            Mark::Frame {
                shape: Shape::Slanted,
                role: Role::Urgent,
                ..
            }
        ));

        #[cfg(windows)]
        {
            let comp = composite_windows(&stage_six, marks);
            assert!(comp.overlay_active);
            // Verify vivid red urgent frame pixels along Stage D button top edge.
            let ty = enter_button.1.round() as u32;
            let x0 = (enter_button.0 + 15.0) as u32;
            let x1 = (enter_button.2 - 5.0) as u32;
            let red_top = (x0..x1)
                .filter(|&x| {
                    let [r, g, b] = comp.image.get_pixel(x, ty).0;
                    r > 180 && r > g.saturating_add(60) && r > b.saturating_add(60)
                })
                .count();
            assert!(
                red_top > 40,
                "Stage D button top edge should show urgent red frame pixels, got {red_top}"
            );
        }
    }

    /// Replaces the numerator digit (`0`) of `0/6` inside the left-card ticket counter of a
    /// normalized 1920x1080 real Scrimmage Stage List fixture with its authentic `6` digit.
    fn edit_stage_list_tickets_to_six(base_1080p: &RgbImage) -> RgbImage {
        assert_eq!(base_1080p.dimensions(), (1920, 1080));
        let mut edited = base_1080p.clone();
        // Measured on 1920x1080 normalized `titles/gakuen-koryukai-stages.png`:
        // `0` spans x=399..414, `/` spans x=415..427, `6` spans x=428..443, y=282..306.
        let src_x0 = 428u32;
        let dst_x0 = 399u32;
        let copy_w = 16u32;
        for y in 281..307 {
            for dx in 0..copy_w {
                let px = *base_1080p.get_pixel(src_x0 + dx, y);
                edited.put_pixel(dst_x0 + dx, y, px);
            }
        }
        edited
    }

    /// Embeds a 16:9 frame into a 4:3 surface (same width, taller height) with top/bottom
    /// padding, mirroring how Blue Archive anchors top-bar elements (`Anchor::Top`) and
    /// vertically centered stage panels (`Anchor::Middle`) on 4:3 screens.
    fn embed_in_4x3(frame_16x9: &RgbImage) -> RgbImage {
        let (w, h) = frame_16x9.dimensions();
        let tall_h = (w as f32 * 3.0 / 4.0).round() as u32;
        let pad_y = (tall_h - h) / 2;
        let top_bar_h = (0.095 * h as f32).round() as u32;
        let right_panel_x = (0.50 * w as f32).round() as u32;
        let mut out = RgbImage::new(w, tall_h);
        // Copy top bar (`Anchor::Top`) across the full width.
        for y in 0..top_bar_h {
            for x in 0..w {
                out.put_pixel(x, y, *frame_16x9.get_pixel(x, y));
            }
        }
        // Copy left academy info card (`Anchor::Middle`) at `pad_y + y`, and right-hand
        // stage list panel (`Anchor::Top`) flush below the top bar, matching real 4:3 Blue Archive.
        for y in top_bar_h..h {
            for x in 0..right_panel_x {
                out.put_pixel(x, pad_y + y, *frame_16x9.get_pixel(x, y));
            }
            for x in right_panel_x..w {
                out.put_pixel(x, y, *frame_16x9.get_pixel(x, y));
            }
        }
        out
    }

    #[test]
    fn non_scrimmage_screens_return_none() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        for rel in [
            "other/home.png",
            "other/momotalk.png",
            "other/event-stages.png",
            "items-16x9-list-top.png",
            "equipment-16x9-top.png",
            "shops/daikessen.png",
            "titles/shimeitehai.png",
            "titles/tokubetsu.png",
            "titles/tokubetsu-stages.png",
            "titles/ninmu-normal.png",
            "titles/shop-normal.png",
        ] {
            let norm = open_norm(rel);
            assert_eq!(
                rec.read_scrimmage(&norm),
                None,
                "{rel} must not be classified as a scrimmage screen"
            );
        }
    }

    #[test]
    fn real_stage_list_fixture_reads_tickets_and_stage_d_button_across_resolutions_and_aspects() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/gakuen-koryukai-stages.png"))
            .expect("gakuen-koryukai-stages fixture opens")
            .to_rgb8();

        // 16:9 captures across supported recognition widths (including 1280px).
        for width in [2354u32, 1920, 1760, 1600, 1500, 1280] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled).into_owned();
            let seen = rec
                .read_scrimmage(&norm)
                .unwrap_or_else(|| panic!("stage list should detect at width {width}"));
            assert_eq!(
                seen.tickets,
                Some(0),
                "real Stage List left-card 0/6 ticket counter must read Some(0) at width {width}"
            );
            let ScrimmageScreen::StageList { enter_button } = seen.screen else {
                panic!("expected StageList at width {width}, got {:?}", seen.screen);
            };
            let (left, top, right, bottom) = enter_button;
            let btn_w = right - left;
            let btn_h = bottom - top;
            assert!(
                (1588.0..=1602.0).contains(&left)
                    && (1748.0..=1762.0).contains(&right)
                    && (152.0..=168.0).contains(&btn_w)
                    && (674.0..=686.0).contains(&top)
                    && (768.0..=780.0).contains(&bottom)
                    && (88.0..=100.0).contains(&btn_h),
                "width {width} Stage D button bounds out of range: {enter_button:?} (w={btn_w:.1}, h={btn_h:.1})"
            );
            assert!(
                guide::for_scrimmage(&seen, &sample_schools()).is_empty(),
                "0/6 tickets must emit no frame at width {width}"
            );
        }

        // 4:3 aspect ratios (1920x1440 and 1280x960) with left card `Anchor::Middle` and
        // right-hand stage list `Anchor::Top`.
        for width in [1920u32, 1280] {
            let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
            let base_16x9 = imageops::resize(&raw, width, h, imageops::FilterType::Triangle);
            let frame_4x3 = embed_in_4x3(&base_16x9);
            let seen_4x3 = rec
                .read_scrimmage(&frame_4x3)
                .unwrap_or_else(|| panic!("4:3 {width} Stage List should detect cleanly"));
            assert_eq!(
                seen_4x3.tickets,
                Some(0),
                "4:3 {width} Stage List left-card 0/6 ticket counter must read Some(0)"
            );
            let ScrimmageScreen::StageList { enter_button } = seen_4x3.screen else {
                panic!(
                    "expected StageList at 4:3 {width}, got {:?}",
                    seen_4x3.screen
                );
            };
            assert!(
                (1588.0..=1602.0).contains(&enter_button.0)
                    && (1748.0..=1762.0).contains(&enter_button.2)
                    && (674.0..=686.0).contains(&enter_button.1)
                    && (768.0..=780.0).contains(&enter_button.3),
                "4:3 {width} Stage D button bounds must match 16:9 reference coords: {enter_button:?}"
            );
        }
    }

    #[test]
    fn real_stage_list_with_tickets_frames_only_stage_d_without_right_edge_bleed() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/gakuen-koryukai-stages.png");
        let with_six = edit_stage_list_tickets_to_six(&base);

        let seen = rec
            .read_scrimmage(&with_six)
            .expect("real Stage List detects with 6/6 tickets");
        assert_eq!(seen.tickets, Some(6));
        let ScrimmageScreen::StageList { enter_button } = seen.screen else {
            panic!("expected StageList, got {:?}", seen.screen);
        };
        assert!(
            (1588.0..=1602.0).contains(&enter_button.0)
                && (1748.0..=1762.0).contains(&enter_button.2),
            "Stage D button must stay tightly bounded: {enter_button:?}"
        );

        let marks = guide::for_scrimmage(&seen, &sample_schools());
        assert_eq!(
            marks,
            vec![Mark::frame(enter_button, Shape::Slanted, Role::Urgent).with_anchor(Anchor::Top)]
        );

        #[cfg(windows)]
        {
            let comp = composite_windows(&with_six, marks);
            assert!(comp.overlay_active);
            let is_urgent_red = |[r, g, b]: [u8; 3]| {
                r > 180 && r > g.saturating_add(60) && r > b.saturating_add(60)
            };
            // Stage D button top edge must show vivid red frame pixels.
            let ty = enter_button.1.round() as u32;
            let red_top = ((enter_button.0 as u32 + 12)..(enter_button.2 as u32 - 4))
                .filter(|&x| is_urgent_red(comp.image.get_pixel(x, ty).0))
                .count();
            assert!(
                red_top > 80,
                "Stage D button top edge must show urgent red frame, got {red_top}"
            );
            // Area past the white card right border toward screen right edge must have ZERO red pixels.
            let red_past_card: usize = (660..790)
                .flat_map(|y| (1790..1920).map(move |x| (x, y)))
                .filter(|&(x, y)| is_urgent_red(comp.image.get_pixel(x, y).0))
                .count();
            assert_eq!(
                red_past_card, 0,
                "urgent frame must never extend past stage card toward right edge"
            );
            // Earlier stage rows A, B, C (y = 225..635) must have ZERO red frame pixels.
            let red_upper_rows: usize = (225..635)
                .flat_map(|y| (1580..1785).map(move |x| (x, y)))
                .filter(|&(x, y)| is_urgent_red(comp.image.get_pixel(x, y).0))
                .count();
            assert_eq!(
                red_upper_rows, 0,
                "only Stage D (highest stage) may be framed, upper rows must stay clean"
            );
        }
    }

    #[test]
    fn detect_stage_buttons_does_not_bleed_into_right_edge_cyan_background() {
        let base = open_norm("titles/gakuen-koryukai-stages.png");
        let mut frame = base.clone();
        // Paint bright cyan background (`is_enter_cyan`) immediately outside the right edge of
        // the stage panel (`x = 1785..1920`), reproducing bright cyan backdrops behind stage rows.
        for y in 190..1040 {
            for x in 1785..1920 {
                frame.put_pixel(x, y, image::Rgb([118, 214, 248]));
            }
        }
        for width in [1920u32, 1600, 1500] {
            let scaled = if width == frame.width() {
                frame.clone()
            } else {
                let h =
                    (frame.height() as f32 * width as f32 / frame.width() as f32).round() as u32;
                imageops::resize(&frame, width, h, imageops::FilterType::Triangle)
            };
            let buttons = detect_stage_buttons(&scaled);
            assert_eq!(
                buttons.len(),
                4,
                "all 4 stage buttons must still be found at width {width}"
            );
            for (idx, &(l, t, r, b)) in buttons.iter().enumerate() {
                let w = r - l;
                assert!(
                    (1588.0..=1604.0).contains(&l)
                        && (1746.0..=1764.0).contains(&r)
                        && (150.0..=170.0).contains(&w),
                    "width {width} row {idx} button bled into right background: ({l:.1}, {t:.1}, {r:.1}, {b:.1}), w={w:.1}"
                );
            }
        }
    }
}
