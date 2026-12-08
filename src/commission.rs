//! Recognition for the 特別依頼 (Special Commission) screens:
//! - Request Select (`依頼選択`: 拠点防衛 and クレジット回収 cards, with left illustration bounds)
//! - Stage Select (`ステージ選択`: scrollable stage rows `01`..`14` / `A`..`N` with slanted cyan
//!   `入場` buttons, locating Stage `14` (`N`) cleanly across scroll positions)
//!
//! Coordinates are expressed in `guide::REF_WIDTH` x `guide::REF_HEIGHT` (1920x1080)
//! reference space and projected/unprojected via `guide::Viewport` and `screen::Anchor`.

use image::RgbImage;

use crate::{
    glyph::{self, Blob, Fonts, bank::Bank},
    guide::{Area as RefArea, Viewport},
    screen::Anchor,
    scrimmage,
    student::Area,
    title,
};

/// Top-left title string of Special Commission screens.
pub const TITLE: &str = "特別依頼";

/// Observed state of a 特別依頼 (Special Commission) screen.
#[derive(Debug, Clone, PartialEq)]
pub struct CommissionSeen {
    /// Which special commission sub-screen is currently displayed.
    pub screen: CommissionScreen,
}

/// Sub-screen inside 特別依頼 (Special Commission).
#[derive(Debug, Clone, PartialEq)]
pub enum CommissionScreen {
    /// Request Select screen showing the 2 cards (0 = 拠点防衛, 1 = クレジット回収).
    ///
    /// Both `cards` and `illustrations` (each card's left illustration box) are in
    /// 1920x1080 reference coordinates `(left, top, right, bottom)`.
    RequestSelect {
        cards: [RefArea; 2],
        illustrations: [RefArea; 2],
    },
    /// Stage Select screen after entering 拠点防衛 or クレジット回収.
    ///
    /// `stage_14_enter` holds Stage 14 (`N`)'s slanted-midpoint `入場` button rectangle in
    /// 1920x1080 reference coordinates when visible, or `None` when scrolled out of view.
    StageSelect { stage_14_enter: Option<RefArea> },
}

/// Stage marker read from the left cell of a Stage Select row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageLabel {
    /// Two-digit stage number (e.g., `01`..`14`).
    Number(u32),
    /// Single uppercase difficulty letter `N` (Stage 14).
    LetterN,
}

impl StageLabel {
    /// Whether this stage marker identifies Stage 14 (`N`).
    pub const fn is_stage_14(self) -> bool {
        matches!(self, Self::Number(14) | Self::LetterN)
    }
}

/// Right-hand panel region kept by `mask_fixture` for special commission fixtures (covers
/// the `Request Select` / `Stage Select` navy header bar, both request cards, the empty
/// area below card 2, and stage list rows).
pub const RIGHT_PANEL: Area = Area {
    from_right: false,
    x: (0.875, 1.770),
    y: (0.105, 0.960),
    anchor: Anchor::Top,
};

/// Reference 1920x1080 rectangles of the 2 Request Select cards, measured directly on
/// `title-tokubetsu-2370.png` (2370x1333 -> 1920x1080):
/// 0 = 拠点防衛 (Base Defense), 1 = クレジット回収 (Credit Retrieval).
pub const REQUEST_CARDS: [RefArea; 2] =
    [(983.5, 232.5, 1860.1, 381.6), (983.5, 393.8, 1860.1, 542.8)];

/// Reference 1920x1080 rectangles of each Request Select card's left illustration box,
/// measured directly on `title-tokubetsu-2370.png` (2370x1333 -> 1920x1080):
/// the artwork starts at the card's left edge (`983.5`) and fades into white around `1406..1408`.
pub const REQUEST_ILLUSTRATIONS: [RefArea; 2] =
    [(983.5, 232.5, 1406.4, 381.6), (983.5, 393.8, 1408.0, 542.8)];

/// Reference 1920x1080 rectangle of the dark navy `Request Select 依頼選択` header bar,
/// measured on `title-tokubetsu-2370.png`: raw `(1189, 145)-(2369, 249)` -> `(963.2, 117.5)-(1919.2, 201.7)`.
const HEADER_BAR: RefArea = (965.0, 125.0, 1910.0, 198.0);

/// Minimum share of dark navy pixels inside `HEADER_BAR` on Request Select.
const HEADER_NAVY_MIN: f32 = 0.40;

/// Nominal unclipped height of a slanted `入場` button in 1920x1080 reference coordinates,
/// measured on `tests/fixtures/other/event-stages.png` (`116.7 px`).
const NOMINAL_BUTTON_H: f32 = 116.7;

/// Screen areas inspected by special commission recognition (used by fixture masking tools).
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

/// Reads the Special Commission sub-screen from a normalized frame, first verifying that
/// the top-left title reads `"特別依頼"`.
pub fn read(image: &RgbImage, glyphs: &Bank, fonts: &Fonts) -> Option<CommissionSeen> {
    if title::read_raw(image, glyphs) != Some(TITLE) {
        return None;
    }
    read_after_title(image, fonts)
}

/// Reads the Special Commission sub-screen from a normalized frame whose top-left title
/// has already been verified as `"特別依頼"`.
pub fn read_after_title(image: &RgbImage, fonts: &Fonts) -> Option<CommissionSeen> {
    let buttons = scrimmage::detect_stage_buttons(image);
    if !buttons.is_empty() {
        let stage_14_enter = buttons
            .into_iter()
            .find(|&btn| read_stage_label(image, fonts, btn).is_some_and(StageLabel::is_stage_14));
        return Some(CommissionSeen {
            screen: CommissionScreen::StageSelect { stage_14_enter },
        });
    }
    let (cards, illustrations) = detect_request_cards(image)?;
    Some(CommissionSeen {
        screen: CommissionScreen::RequestSelect {
            cards,
            illustrations,
        },
    })
}

/// Luminance of an RGB pixel (Rec. 601).
#[inline]
fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

/// Whether `c` is the bright neutral off-white background of request/stage cards.
#[inline]
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    r >= 215 && g >= 215 && b >= 215 && r.max(g).max(b) - r.min(g).min(b) <= 30
}

/// Whether `c` is the dark ink of card labels or stage numbers.
#[inline]
fn is_dark_ink(c: [u8; 3]) -> bool {
    luma(c) < 130.0
}

/// Slightly stricter ink threshold for upright stage numbers/letters so anti-aliased
/// digit edges stay cleanly separated at 1500p/1600p while ignoring light-grey dividers.
#[inline]
fn is_stage_ink(c: [u8; 3]) -> bool {
    luma(c) < 125.0
}

/// Whether `c` is the dark navy fill of the `Request Select` header bar.
#[inline]
fn is_header_navy([r, g, b]: [u8; 3]) -> bool {
    r < 75 && g < 100 && b >= 55 && b > r + 15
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

/// Verifies the Request Select layout and returns `(cards, illustrations)` in 1920x1080
/// reference coordinates (`[拠点防衛, クレジット回収]`).
pub fn detect_request_cards(image: &RgbImage) -> Option<([RefArea; 2], [RefArea; 2])> {
    let vp = Viewport::new(image.width(), image.height())?;
    let header_px = ref_to_px(&vp, HEADER_BAR, Anchor::Top)?;
    if area_share(image, header_px, is_header_navy) < HEADER_NAVY_MIN {
        return None;
    }

    let mut cards = REQUEST_CARDS;
    let mut illustrations = REQUEST_ILLUSTRATIONS;

    for (idx, card) in REQUEST_CARDS.iter().enumerate() {
        // Right text half: white card with dark Japanese title and subtitle text.
        let right_half = (1520.0, card.1 + 10.0, 1850.0, card.3 - 10.0);
        let right_px = ref_to_px(&vp, right_half, Anchor::Top)?;
        let white = area_share(image, right_px, is_card_white);
        let dark = area_share(image, right_px, is_dark_ink);
        if white < 0.60 || !(0.015..=0.35).contains(&dark) {
            return None;
        }

        // Left illustration half: contains dark/coloured stage artwork, never mostly white.
        let left_half = (995.0, card.1 + 10.0, 1350.0, card.3 - 10.0);
        let left_px = ref_to_px(&vp, left_half, Anchor::Top)?;
        if area_share(image, left_px, is_card_white) > 0.50 {
            return None;
        }

        let (top, bottom, right) =
            refine_card_bounds(image, &vp, *card).unwrap_or((card.1, card.3, card.2));
        cards[idx] = (card.0, top, right, bottom);

        let illust_right = refine_illustration_right(image, &vp, card.0, top, bottom)
            .unwrap_or(REQUEST_ILLUSTRATIONS[idx].2);
        illustrations[idx] = (card.0, top, illust_right, bottom);
    }

    // Verify clean inter-card gap between Card 0 (拠点防衛) and Card 1 (クレジット回収).
    if let Some(gap_px) = ref_to_px(&vp, (1520.0, 383.0, 1850.0, 392.0), Anchor::Top)
        && area_share(image, gap_px, is_card_white) > 0.35
    {
        return None;
    }

    // Verify there is NO 3rd white card below Card 1 (rejects 3-card Scrimmage and 5-card Bounty).
    if let Some(below_px) = ref_to_px(&vp, (1520.0, 560.0, 1850.0, 700.0), Anchor::Top)
        && area_share(image, below_px, is_card_white) > 0.45
    {
        return None;
    }

    Some((cards, illustrations))
}

/// Refines a Request Select card's `(top, bottom, right)` in 1920x1080 reference coordinates
/// by walking outward along the pure-white strip (`x: 1445..1505`, strictly between the left
/// illustration ending at `<= 1408` and the card title starting at `>= 1520.6`).
fn refine_card_bounds(
    image: &RgbImage,
    vp: &Viewport,
    nominal: RefArea,
) -> Option<(f32, f32, f32)> {
    let search_y0 = (nominal.1 - 12.0).max(0.0);
    let search_y1 = (nominal.3 + 12.0).min(1080.0);
    let (left, top, right, bottom) =
        ref_to_px(vp, (1445.0, search_y0, 1505.0, search_y1), Anchor::Top)?;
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

/// Refines the right boundary where a Request Select card's left illustration fades into
/// white background by scanning leftward from the pure-white strip (`x = 1445`).
fn refine_illustration_right(
    image: &RgbImage,
    vp: &Viewport,
    card_left: f32,
    top: f32,
    bottom: f32,
) -> Option<f32> {
    let (x_min, py0, x_max, py1) = ref_to_px(
        vp,
        (card_left + 260.0, top + 14.0, 1445.0, bottom - 14.0),
        Anchor::Top,
    )?;
    let col_h = (py1 - py0) as f32;
    let is_white_col = |x: u32| -> bool {
        let mut white = 0u32;
        for y in py0..py1 {
            if is_card_white(image.get_pixel(x, y).0) {
                white += 1;
            }
        }
        white as f32 >= col_h * 0.85
    };
    let mut x = x_max.saturating_sub(1);
    while x > x_min && is_white_col(x) {
        x -= 1;
    }
    let (ref_x, _) = vp.unproject((x as f32 + 1.0, 0.0), Anchor::Top);
    let w = ref_x - card_left;
    (300.0..=470.0).contains(&w).then_some(ref_x)
}

/// Traces the left edge of the white stage-row card containing `button` by walking leftward
/// along the clean white strips near the top and bottom of the button.
fn trace_stage_row_left(image: &RgbImage, vp: &Viewport, button: RefArea) -> Option<f32> {
    let start_x = (button.0 - 20.0).max(940.0);
    let (min_x, _, max_x, _) = ref_to_px(vp, (940.0, button.1, start_x, button.3), Anchor::Top)?;
    let (_, top_strip_y0) = vp.point((0.0, button.1 + 4.0), Anchor::Top);
    let (_, top_strip_y1) = vp.point((0.0, button.1 + 12.0), Anchor::Top);
    let (_, bot_strip_y0) = vp.point((0.0, button.3 - 12.0), Anchor::Top);
    let (_, bot_strip_y1) = vp.point((0.0, button.3 - 4.0), Anchor::Top);

    let clamp_y = |v: f32| (v.round().clamp(0.0, vp.height as f32) as u32).min(image.height());
    let (ty0, ty1) = (clamp_y(top_strip_y0), clamp_y(top_strip_y1));
    let (by0, by1) = (clamp_y(bot_strip_y0), clamp_y(bot_strip_y1));

    let is_white_col = |x: u32| -> bool {
        let strip_ok = |y0: u32, y1: u32| -> bool {
            if y0 >= y1 {
                return false;
            }
            let mut hits = 0u32;
            for y in y0..y1 {
                if is_card_white(image.get_pixel(x, y).0) {
                    hits += 1;
                }
            }
            hits * 2 >= (y1 - y0)
        };
        strip_ok(ty0, ty1) || strip_ok(by0, by1)
    };

    if max_x <= min_x || !is_white_col(max_x.saturating_sub(1)) {
        return None;
    }

    let max_gap = (6.0 * vp.scale).round().max(2.0) as u32;
    let mut last_white = max_x.saturating_sub(1);
    let mut gap = 0u32;
    let mut x = last_white;
    while x > min_x {
        x -= 1;
        if is_white_col(x) {
            last_white = x;
            gap = 0;
        } else {
            gap += 1;
            if gap > max_gap {
                break;
            }
        }
    }

    let (card_left, _) = vp.unproject((last_white as f32, 0.0), Anchor::Top);
    let width = button.2 - card_left;
    ((950.0..=1180.0).contains(&card_left) && width >= 550.0).then_some(card_left)
}

/// Reads the stage marker (`01`..`14` or single uppercase letter `N`) from the left column
/// of the stage row owning `button`.
///
/// Returns `None` if the row card cannot be traced, the label is clipped off-screen, or the
/// glyphs cannot be classified with high confidence (never guesses).
pub fn read_stage_label(image: &RgbImage, fonts: &Fonts, button: RefArea) -> Option<StageLabel> {
    let vp = Viewport::new(image.width(), image.height())?;
    let card_left = trace_stage_row_left(image, &vp, button)?;

    // Recover the row's unclipped top edge even when the top-most visible row is partially
    // scrolled above the viewport header.
    let btn_h = button.3 - button.1;
    let row_top = if button.1 < 235.0 && btn_h < 108.0 {
        button.3 - NOMINAL_BUTTON_H
    } else {
        button.1
    };

    // Left badge cell: strictly inside the white card (`card_left + 10..114`), above the
    // 3 stars (digits sit at `row_top + 24..58`, stars begin at `row_top + 71`).
    let ref_bottom_max = vp.bottom_ref_in_top(1080.0);
    let label_area = (
        card_left + 10.0,
        (row_top + 10.0).max(0.0),
        card_left + 114.0,
        (row_top + 66.0).min(ref_bottom_max),
    );
    let rect = ref_to_px(&vp, label_area, Anchor::Top)?;
    let (mask, width, height) = glyph::mask(image, rect, is_stage_ink, 0.0);
    let (mut blobs, on) = glyph::blobs(mask, width, height, false);

    // Reject edge-touching blobs (clipped digits or card borders).
    blobs.retain(|b| {
        b.left > 0 && b.top > 0 && b.right + 1 < width as u32 && b.bottom + 1 < height as u32
    });
    let tallest = blobs.iter().map(Blob::height).max().unwrap_or(0);
    let min_tallest = (14.0 * vp.scale).round().max(10.0) as u32;
    if tallest < min_tallest {
        return None;
    }
    let min_h = (tallest as f32 * 0.65).round() as u32;
    let min_w = (tallest as f32 * 0.15).floor().max(2.0) as u32;
    let max_w = (tallest as f32 * 1.35).ceil() as u32;
    blobs.retain(|b| {
        let bw = b.right - b.left + 1;
        b.height() >= min_h && bw >= min_w && bw <= max_w
    });
    if blobs.is_empty() || blobs.len() > 2 {
        return None;
    }

    // Require blobs to sit on a single horizontal baseline.
    let mut bottoms: Vec<u32> = blobs.iter().map(|b| b.bottom).collect();
    bottoms.sort_unstable();
    let median_bottom = bottoms[bottoms.len() / 2];
    let baseline_tol = (tallest as f32 * 0.18).round().max(2.0) as u32;
    if blobs
        .iter()
        .any(|b| b.bottom.abs_diff(median_bottom) > baseline_tol)
    {
        return None;
    }

    match blobs.as_slice() {
        [first, second] => {
            let s1 = glyph::normalized(&on, width, height, first);
            let s2 = glyph::normalized(&on, width, height, second);
            let d1 = classify_stage_digit(fonts, &s1)?;
            let d2 = classify_stage_digit(fonts, &s2)?;
            let n = d1.to_digit(10)? * 10 + d2.to_digit(10)?;
            (1..=99).contains(&n).then_some(StageLabel::Number(n))
        }
        [single] => is_letter_n(&on, width, single).then_some(StageLabel::LetterN),
        _ => None,
    }
}

/// Classifies a normalized upright stage digit using the embedded upright digit glyph banks.
fn classify_stage_digit(fonts: &Fonts, shape: &[f32]) -> Option<char> {
    for style in ["digits", "bond", "price", "bar"] {
        if let Some(ch) = fonts.character_among(style, shape, |c| c.is_ascii_digit()) {
            return Some(ch);
        }
    }
    None
}

/// Geometric verifier for a bold upright sans-serif uppercase `'N'` glyph blob, designed to
/// match `'N'` cleanly while rejecting `'A'`..`'M'` and digits `'0'`..`'9'`.
fn is_letter_n(on: &[bool], width: usize, blob: &Blob) -> bool {
    let bw = (blob.right - blob.left + 1) as f32;
    let bh = blob.height() as f32;
    let aspect = bw / bh;
    if !(0.52..=1.15).contains(&aspect) {
        return false;
    }

    // Helper returning the fraction of pixels filled inside a normalized box `[u0..u1, v0..v1]`.
    let fill = |u0: f32, v0: f32, u1: f32, v1: f32| -> f32 {
        let x0 = blob.left + (u0 * bw).floor().max(0.0) as u32;
        let x1 = (blob.left + (u1 * bw).ceil() as u32).min(blob.right + 1);
        let y0 = blob.top + (v0 * bh).floor().max(0.0) as u32;
        let y1 = (blob.top + (v1 * bh).ceil() as u32).min(blob.bottom + 1);
        if x0 >= x1 || y0 >= y1 {
            return 0.0;
        }
        let mut hits = 0u32;
        let total = (x1 - x0) * (y1 - y0);
        for y in y0..y1 {
            for x in x0..x1 {
                if on[y as usize * width + x as usize] {
                    hits += 1;
                }
            }
        }
        hits as f32 / total as f32
    };

    // Count how many rows have ink in the left stem `[0..28%]` and right stem `[72..100%]`.
    let stem_coverage = |u0: f32, u1: f32| -> f32 {
        let x0 = blob.left + (u0 * bw).floor().max(0.0) as u32;
        let x1 = (blob.left + (u1 * bw).ceil() as u32).min(blob.right + 1);
        if x0 >= x1 {
            return 0.0;
        }
        let mut rows_on = 0u32;
        for y in blob.top..=blob.bottom {
            if (x0..x1).any(|x| on[y as usize * width + x as usize]) {
                rows_on += 1;
            }
        }
        rows_on as f32 / bh
    };

    let left_stem = stem_coverage(0.0, 0.28);
    let right_stem = stem_coverage(0.72, 1.0);
    if left_stem < 0.85 || right_stem < 0.85 {
        return false;
    }

    // Top-center and bottom-center must be open (rejects A, B, C, D, E, F, G, O, U, 0, 8, etc.).
    let top_mid = fill(0.42, 0.0, 0.62, 0.16);
    let bot_mid = fill(0.38, 0.84, 0.58, 1.0);
    if top_mid > 0.22 || bot_mid > 0.22 {
        return false;
    }

    // Descending diagonal from top-left to bottom-right: center filled, and strong asymmetry
    // (top-left + bottom-right >> top-right + bottom-left), rejecting H and M cleanly.
    let center = fill(0.38, 0.36, 0.62, 0.64);
    let diag_tl = fill(0.24, 0.16, 0.48, 0.44);
    let diag_br = fill(0.52, 0.56, 0.76, 0.84);
    let anti_tr = fill(0.54, 0.12, 0.74, 0.38);
    let anti_bl = fill(0.26, 0.62, 0.46, 0.88);

    center >= 0.30 && diag_tl >= 0.25 && diag_br >= 0.25 && anti_tr <= 0.12 && anti_bl <= 0.12
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{Rgb, imageops};

    use super::*;
    use crate::{
        Recognizer,
        guide::{self, Align, CREDIT_ICON, Mark, Role, Shape, TOP_REPORT_ICON},
        screen, view,
        work::{CommissionRow, HeldCell},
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

    fn sample_commission(report_students: f64, credit_students: Option<f64>) -> CommissionRow {
        CommissionRow {
            credits_name: "クレジット回収".to_owned(),
            credits: credit_students.map(|n| (n * 10_000_000.0) as u64),
            credits_each: 10_000_000,
            credit_students,
            reports_name: "拠点防衛".to_owned(),
            report_tiers: [
                None,
                None,
                None,
                Some(HeldCell {
                    id: 13,
                    name: "最上級レポート".to_owned(),
                    icon: TOP_REPORT_ICON.to_owned(),
                    held: None,
                    need: None,
                }),
            ],
            report_exp: (report_students * 1_000_000.0) as u64,
            report_about: false,
            exp_each: 1_000_000,
            report_students,
        }
    }

    /// Builds a 1920x1080 Special Commission Stage Select test frame by combining the
    /// authentic `"特別依頼"` top bar from `titles/tokubetsu.png` with 4 authentic stage
    /// rows (09..12, including slanted cyan `入場` buttons) from `other/event-stages.png`.
    fn compose_stage_select_1080p(tokubetsu_1080p: &RgbImage) -> RgbImage {
        let mut frame = tokubetsu_1080p.clone();
        let event_raw = image::open(fixtures_dir().join("other/event-stages.png"))
            .expect("event-stages opens")
            .to_rgb8();
        let event_1080p = imageops::resize(&event_raw, 1920, 1080, imageops::FilterType::Triangle);
        // Copy rows 1..4 of event-stages (stages 09, 10, 11, 12 at y=350..1030) onto the
        // right panel starting at y=220 so all 4 rows sit cleanly inside the right panel.
        let src_y0 = 350u32;
        let dst_y0 = 220u32;
        let copy_h = 680u32;
        for dy in 0..copy_h {
            for x in 960..1880 {
                let px = *event_1080p.get_pixel(x, src_y0 + dy);
                frame.put_pixel(x, dst_y0 + dy, px);
            }
        }
        frame
    }

    /// Replaces the left stage number cell of a row in `frame` (1920x1080) with clean
    /// bold dark-navy digits or an uppercase letter rendered at authentic stage-number size.
    fn paint_stage_label(frame: &mut RgbImage, btn: RefArea, label: &str) {
        let vp = Viewport::new(frame.width(), frame.height()).expect("viewport");
        let card_left = trace_stage_row_left(frame, &vp, btn).expect("row left");
        let x0 = (card_left + 12.0).round() as u32;
        let x1 = (card_left + 112.0).round() as u32;
        let y0 = (btn.1 + 14.0).round() as u32;
        let y1 = (btn.1 + 64.0).round() as u32;
        // Clear badge cell to clean card white.
        for y in y0..y1 {
            for x in x0..x1 {
                frame.put_pixel(x, y, Rgb([242, 245, 248]));
            }
        }
        let ink = Rgb([45, 58, 78]);
        let cy = btn.1 + 24.0;
        let ch: u32 = 33;
        match label {
            "14" => {
                // Draw '1' at x = card_left + 36..52 and '4' at x = card_left + 60..88.
                draw_digit_1(
                    frame,
                    (card_left + 38.0).round() as u32,
                    cy.round() as u32,
                    ink,
                );
                draw_digit_4(
                    frame,
                    (card_left + 62.0).round() as u32,
                    cy.round() as u32,
                    ink,
                );
            }
            "13" => {
                draw_digit_1(
                    frame,
                    (card_left + 38.0).round() as u32,
                    cy.round() as u32,
                    ink,
                );
                draw_digit_3(
                    frame,
                    (card_left + 62.0).round() as u32,
                    cy.round() as u32,
                    ink,
                );
            }
            letter if letter.len() == 1 => {
                let c = letter.chars().next().expect("single char");
                draw_uppercase_letter(
                    frame,
                    c,
                    (card_left + 46.0).round() as u32,
                    cy.round() as u32,
                    26,
                    ch,
                    ink,
                );
            }
            other => panic!("unsupported test label {other}"),
        }
    }

    fn fill_rect(frame: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, color: Rgb<u8>) {
        for y in y0..y1 {
            for x in x0..x1 {
                frame.put_pixel(x, y, color);
            }
        }
    }

    fn draw_digit_1(frame: &mut RgbImage, x: u32, y: u32, color: Rgb<u8>) {
        // Bold upright '1' matching Blue Archive sans-serif proportions (~14x33 px).
        fill_rect(frame, x + 7, y, x + 13, y + 33, color);
        fill_rect(frame, x + 2, y + 3, x + 8, y + 8, color);
    }

    fn draw_digit_3(frame: &mut RgbImage, x: u32, y: u32, color: Rgb<u8>) {
        fill_rect(frame, x + 2, y, x + 20, y + 5, color);
        fill_rect(frame, x + 16, y, x + 22, y + 33, color);
        fill_rect(frame, x + 6, y + 14, x + 20, y + 19, color);
        fill_rect(frame, x + 2, y + 28, x + 20, y + 33, color);
    }

    fn draw_digit_4(frame: &mut RgbImage, x: u32, y: u32, color: Rgb<u8>) {
        // Bold upright '4' matching Blue Archive sans-serif (~24x33 px): right stem,
        // crossbar at y+20..25, and diagonal from (x+15, y) to (x+1, y+21).
        fill_rect(frame, x + 14, y, x + 20, y + 33, color);
        fill_rect(frame, x, y + 20, x + 24, y + 25, color);
        for dy in 0..22u32 {
            let lx = x + 14 - (dy * 14 / 22);
            fill_rect(frame, lx, y + dy, lx + 5, y + dy + 2, color);
        }
    }

    fn draw_uppercase_letter(
        frame: &mut RgbImage,
        ch: char,
        left: u32,
        top: u32,
        width: u32,
        height: u32,
        color: Rgb<u8>,
    ) {
        let stroke = 5u32;
        let mut rect =
            |x0, y0, x1, y1| fill_rect(frame, left + x0, top + y0, left + x1, top + y1, color);
        match ch {
            'N' => {
                rect(0, 0, stroke, height);
                rect(width - stroke, 0, width, height);
                for dy in 0..height {
                    let dx = (dy * (width - stroke)) / height;
                    rect(dx, dy, (dx + stroke).min(width), dy + 1);
                }
            }
            'H' => {
                rect(0, 0, stroke, height);
                rect(width - stroke, 0, width, height);
                rect(0, height / 2 - 2, width, height / 2 + 3);
            }
            'M' => {
                rect(0, 0, stroke, height);
                rect(width - stroke, 0, width, height);
                let apex = height * 3 / 4;
                for dy in 0..apex {
                    let dx = (dy * (width / 2 - 2)) / apex;
                    rect(dx, dy, dx + 4, dy + 1);
                    rect(width - dx - 4, dy, width - dx, dy + 1);
                }
            }
            'A' => {
                let mid = width / 2;
                rect(mid - 3, 0, mid + 3, stroke);
                rect(0, height / 2, width, height / 2 + stroke);
                for dy in 0..height {
                    let spread = (dy * (mid - 2)) / height;
                    rect(mid - spread - 2, dy, mid - spread + 2, dy + 1);
                    rect(mid + spread - 2, dy, mid + spread + 2, dy + 1);
                }
            }
            'D' => {
                rect(0, 0, stroke, height);
                rect(0, 0, width - 4, stroke);
                rect(0, height - stroke, width - 4, height);
                rect(width - stroke, 4, width, height - 4);
            }
            'U' => {
                rect(0, 0, stroke, height);
                rect(width - stroke, 0, width, height);
                rect(0, height - stroke, width, height);
            }
            other => panic!("unsupported test letter {other}"),
        }
    }

    #[test]
    fn real_tokubetsu_fixture_detects_request_select_and_illustrations_across_widths() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/tokubetsu.png"))
            .expect("tokubetsu fixture opens")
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
                .read_commission(&norm)
                .unwrap_or_else(|| panic!("tokubetsu should detect at width {width}"));
            let CommissionScreen::RequestSelect {
                cards,
                illustrations,
            } = seen.screen
            else {
                panic!(
                    "expected RequestSelect at width {width}, got {:?}",
                    seen.screen
                );
            };
            for (i, (got, expected)) in cards.iter().zip(REQUEST_CARDS.iter()).enumerate() {
                assert!(
                    (got.0 - expected.0).abs() <= 3.5
                        && (got.1 - expected.1).abs() <= 3.5
                        && (got.2 - expected.2).abs() <= 3.5
                        && (got.3 - expected.3).abs() <= 3.5,
                    "width {width} card {i} bounds drift: got {got:?}, expected {expected:?}"
                );
            }
            for (i, (got, expected)) in illustrations
                .iter()
                .zip(REQUEST_ILLUSTRATIONS.iter())
                .enumerate()
            {
                assert!(
                    (got.0 - expected.0).abs() <= 3.5
                        && (got.1 - expected.1).abs() <= 3.5
                        && (got.2 - expected.2).abs() <= 20.0
                        && (got.3 - expected.3).abs() <= 3.5,
                    "width {width} illustration {i} bounds drift: got {got:?}, expected {expected:?}"
                );
                assert!(
                    got.2 < 1460.0 && got.2 - got.0 >= 350.0,
                    "illustration {i} stays on left half of card at width {width}: {got:?}"
                );
            }
            assert!(
                cards[0].3 < cards[1].1,
                "request cards must be vertically separated at width {width}: {cards:?}"
            );
        }
    }

    #[test]
    fn request_select_places_icon_plates_at_bottom_left_of_illustrations_matching_work_tab() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/tokubetsu.png");
        let seen = rec
            .read_commission(&base)
            .expect("tokubetsu RequestSelect detects");
        let CommissionScreen::RequestSelect { illustrations, .. } = seen.screen else {
            panic!("expected RequestSelect");
        };

        // Reports fewer than credits -> 拠点防衛 Warn, クレジット回収 Good (matching Work tab).
        let comm = sample_commission(4.29, Some(9.84));
        let expected_rows = view::commission_rows(&comm);
        let marks = guide::for_commission(&seen, &comm);
        assert_eq!(marks.len(), 2, "RequestSelect emits exactly 2 icon plates");

        let want = [
            (
                illustrations[0],
                TOP_REPORT_ICON,
                expected_rows[0].students.as_str(),
                Role::Warn,
            ),
            (
                illustrations[1],
                CREDIT_ICON,
                expected_rows[1].students.as_str(),
                Role::Good,
            ),
        ];
        for (idx, (mark, (illust, want_icon, want_text, want_role))) in
            marks.iter().zip(want).enumerate()
        {
            let Mark::Plate {
                at,
                height,
                align,
                role,
                icon,
                text,
                anchor,
            } = mark
            else {
                panic!("mark {idx} must be Mark::Plate");
            };
            assert_eq!(icon.as_deref(), Some(want_icon), "card {idx} icon matches");
            assert_eq!(text, want_text, "card {idx} n人分 text matches Work tab");
            assert_eq!(*role, want_role, "card {idx} colour role matches Work tab");
            assert_eq!(
                *align,
                Align::Left,
                "card {idx} left-aligned in illustration"
            );
            assert_eq!(*anchor, Anchor::Top, "card {idx} top-anchored");
            // Plate sits cleanly inside the bottom-left quadrant of the left illustration.
            assert!(
                at.0 >= illust.0 && at.0 <= illust.0 + 30.0,
                "card {idx} plate x={} sits near illustration left {}",
                at.0,
                illust.0
            );
            let plate_top = at.1 - height * 0.5;
            let plate_bottom = at.1 + height * 0.5;
            assert!(
                plate_top >= f32::midpoint(illust.1, illust.3) - 8.0
                    && plate_bottom <= illust.3
                    && illust.3 - plate_bottom <= 24.0,
                "card {idx} plate y=[{plate_top}, {plate_bottom}] sits at bottom-left of illustration [{}, {}]",
                illust.1,
                illust.3
            );
        }

        #[cfg(windows)]
        {
            let composed = composite_windows(&base, marks);
            assert!(
                composed.overlay_active,
                "Direct2D overlay compositing active"
            );
            assert_eq!(
                composed
                    .overlay_meta
                    .as_ref()
                    .and_then(|m| m.get("renderer"))
                    .and_then(|v| v.as_str()),
                Some("direct2d")
            );
            let vp = Viewport::new(base.width(), base.height()).expect("viewport");
            for (idx, illust) in illustrations.iter().enumerate() {
                let (x0, y0, x1, y1) = ref_to_px(&vp, *illust, Anchor::Top).expect("rect");
                let mut changed = 0u32;
                for y in y0..y1 {
                    for x in x0..x1 {
                        if composed.image.get_pixel(x, y) != base.get_pixel(x, y) {
                            changed += 1;
                        }
                    }
                }
                assert!(
                    changed > 400,
                    "Direct2D overlay must paint icon+plate inside card {idx} illustration (changed={changed})"
                );
            }
        }
    }

    #[test]
    fn event_stages_reads_authentic_two_digit_stage_numbers_for_every_row() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("other/event-stages.png"))
            .expect("event-stages opens")
            .to_rgb8();
        for width in [2222u32, 1920, 1760, 1600, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled).into_owned();
            let (_, fonts) = rec.references(&norm);
            let buttons = scrimmage::detect_stage_buttons(&norm);
            assert_eq!(
                buttons.len(),
                5,
                "event-stages has 5 visible stage rows at width {width}"
            );

            let labels: Vec<Option<StageLabel>> = buttons
                .iter()
                .map(|&btn| read_stage_label(&norm, fonts, btn))
                .collect();
            assert_eq!(
                labels,
                vec![
                    Some(StageLabel::Number(8)),
                    Some(StageLabel::Number(9)),
                    Some(StageLabel::Number(10)),
                    Some(StageLabel::Number(11)),
                    Some(StageLabel::Number(12)),
                ],
                "authentic stage numbers 08..12 must read accurately at width {width}"
            );
        }
    }

    #[test]
    fn stage_select_frames_only_stage_14_across_scroll_positions_and_hides_when_scrolled_out() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/tokubetsu.png");
        let stage_base = compose_stage_select_1080p(&base);
        let buttons = scrimmage::detect_stage_buttons(&stage_base);
        assert_eq!(buttons.len(), 4, "composed stage list exposes 4 rows");

        // 1) Stage 14 scrolled out of view (rows 09, 10, 11, 12 only): StageSelect with None.
        let scrolled_out = rec
            .read_commission(&stage_base)
            .expect("StageSelect detects even when Stage 14 is scrolled out");
        assert_eq!(
            scrolled_out.screen,
            CommissionScreen::StageSelect {
                stage_14_enter: None,
            },
            "rows 09..12 must not match Stage 14"
        );
        let comm = sample_commission(5.0, Some(8.0));
        assert!(
            guide::for_commission(&scrolled_out, &comm).is_empty(),
            "StageSelect without Stage 14 emits no frame"
        );

        // 2) Stage 14 visible at top (row 0), middle (row 2), and bottom (row 3) scroll positions.
        for target_row in [0usize, 2, 3] {
            let mut frame = stage_base.clone();
            if target_row > 0 {
                paint_stage_label(&mut frame, buttons[target_row - 1], "13");
            }
            paint_stage_label(&mut frame, buttons[target_row], "14");

            let seen = rec
                .read_commission(&frame)
                .unwrap_or_else(|| panic!("StageSelect detects with Stage 14 at row {target_row}"));
            let CommissionScreen::StageSelect {
                stage_14_enter: Some(enter_btn),
            } = seen.screen
            else {
                panic!(
                    "expected Stage 14 at row {target_row}, got {:?}",
                    seen.screen
                );
            };
            assert!(
                (enter_btn.0 - buttons[target_row].0).abs() <= 2.0
                    && (enter_btn.1 - buttons[target_row].1).abs() <= 2.0
                    && (enter_btn.2 - buttons[target_row].2).abs() <= 2.0
                    && (enter_btn.3 - buttons[target_row].3).abs() <= 2.0,
                "Stage 14 button at row {target_row} matches exact row button"
            );

            let marks = guide::for_commission(&seen, &comm);
            assert_eq!(
                marks,
                vec![Mark::frame(enter_btn, Shape::Slanted, Role::Urgent).with_anchor(Anchor::Top)],
                "Stage 14 emits exactly one slanted urgent frame on its 入場 button"
            );

            #[cfg(windows)]
            if target_row == 3 {
                let composed = composite_windows(&frame, marks);
                assert!(composed.overlay_active);
                let vp = Viewport::new(frame.width(), frame.height()).expect("viewport");
                let (bx0, by0, bx1, by1) = ref_to_px(
                    &vp,
                    (
                        enter_btn.0 - 20.0,
                        enter_btn.1 - 15.0,
                        enter_btn.2 + 20.0,
                        enter_btn.3 + 15.0,
                    ),
                    Anchor::Top,
                )
                .expect("btn rect");
                let mut changed = 0u32;
                for y in by0..by1 {
                    for x in bx0..bx1 {
                        if composed.image.get_pixel(x, y) != frame.get_pixel(x, y) {
                            changed += 1;
                        }
                    }
                }
                assert!(
                    changed > 300,
                    "Direct2D overlay must paint frame on Stage 14 入場 button (changed={changed})"
                );
            }
        }
    }

    #[test]
    fn stage_select_accepts_letter_n_and_rejects_other_difficulty_letters() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/tokubetsu.png");
        let stage_base = compose_stage_select_1080p(&base);
        let buttons = scrimmage::detect_stage_buttons(&stage_base);

        // Single-letter 'N' matches Stage 14.
        let mut with_n = stage_base.clone();
        paint_stage_label(&mut with_n, buttons[2], "N");
        let seen = rec
            .read_commission(&with_n)
            .expect("StageSelect detects letter N");
        assert_eq!(
            seen.screen,
            CommissionScreen::StageSelect {
                stage_14_enter: Some(buttons[2]),
            },
            "single letter N matches Stage 14 row"
        );

        // Letters A, D, H, M, U must NOT match Stage 14.
        for wrong in ["A", "D", "H", "M", "U"] {
            let mut frame = stage_base.clone();
            paint_stage_label(&mut frame, buttons[2], wrong);
            let seen = rec
                .read_commission(&frame)
                .unwrap_or_else(|| panic!("StageSelect detects with letter {wrong}"));
            assert_eq!(
                seen.screen,
                CommissionScreen::StageSelect {
                    stage_14_enter: None,
                },
                "letter {wrong} must never match Stage 14"
            );
        }
    }

    #[test]
    fn real_tokubetsu_stages_fixture_frames_stage_14_tightly_without_cyan_background_bleed() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/tokubetsu-stages.png"))
            .expect("tokubetsu-stages fixture opens")
            .to_rgb8();

        for width in [2354u32, 1920, 1760, 1600, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled).into_owned();
            let seen = rec
                .read_commission(&norm)
                .unwrap_or_else(|| panic!("tokubetsu-stages should detect at width {width}"));
            let CommissionScreen::StageSelect {
                stage_14_enter: Some(btn),
            } = seen.screen
            else {
                panic!(
                    "expected StageSelect with Stage 14 at width {width}, got {:?}",
                    seen.screen
                );
            };
            let w = btn.2 - btn.0;
            assert!(
                (1588.0..=1602.0).contains(&btn.0)
                    && (1748.0..=1762.0).contains(&btn.2)
                    && (152.0..=168.0).contains(&w),
                "width {width} Stage 14 button bled into cyan background: {btn:?} (w={w:.1})"
            );
        }

        #[cfg(windows)]
        {
            let norm = screen::normalize(&raw).into_owned();
            let seen = rec
                .read_commission(&norm)
                .expect("tokubetsu-stages detects");
            let CommissionScreen::StageSelect {
                stage_14_enter: Some(btn),
            } = seen.screen
            else {
                unreachable!()
            };
            let marks = guide::for_commission(&seen, &sample_commission(5.0, Some(8.0)));
            assert_eq!(marks.len(), 1);
            let comp = composite_windows(&norm, marks);
            assert!(comp.overlay_active);
            let is_urgent_red = |[r, g, b]: [u8; 3]| {
                r > 180 && r > g.saturating_add(60) && r > b.saturating_add(60)
            };
            let ty = btn.1.round() as u32;
            let red_top = ((btn.0 as u32 + 12)..(btn.2 as u32 - 4))
                .filter(|&x| is_urgent_red(comp.image.get_pixel(x, ty).0))
                .count();
            assert!(
                red_top > 80,
                "Stage 14 button top edge must show urgent red frame, got {red_top}"
            );
            let red_past_card: usize = ((btn.1 as u32).saturating_sub(15)
                ..(btn.3 as u32 + 15).min(norm.height()))
                .flat_map(|y| (1790..1920).map(move |x| (x, y)))
                .filter(|&(x, y)| is_urgent_red(comp.image.get_pixel(x, y).0))
                .count();
            assert_eq!(
                red_past_card, 0,
                "Stage 14 urgent frame must never bleed past card into cyan background"
            );
        }
    }

    #[test]
    fn non_commission_screens_never_detect_as_commission() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        for rel in [
            "titles/gakuen-koryukai.png",
            "titles/gakuen-koryukai-stages.png",
            "titles/shimeitehai.png",
            "titles/shop-normal.png",
            "titles/ninmu-normal.png",
            "other/event-stages.png",
            "other/home.png",
            "other/momotalk.png",
        ] {
            let norm = open_norm(rel);
            assert_eq!(
                rec.read_commission(&norm),
                None,
                "non-commission screen {rel} must return None"
            );
        }
        // Even calling detect_request_cards directly on 3-card Scrimmage must reject!
        let gakuen = open_norm("titles/gakuen-koryukai.png");
        assert_eq!(
            detect_request_cards(&gakuen),
            None,
            "3-card Scrimmage Academy Select must be rejected by 2-card Request Select detector"
        );
    }
}
