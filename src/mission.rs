//! Recognition for the 任務 (Mission) screen:
//! - Current Area number from the left `Area N` badge
//! - Selected difficulty tab (`Normal` vs `Hard`)
//! - Visible stage rows (e.g. `14-2`, `14-3`, ...) with each row's slanted cyan `入場`
//!   button rectangle, dynamically tracking any scroll position.
//!
//! Works regardless of whether a mission drop-rate campaign is active (unlike `campaign::read`,
//! which intentionally requires a campaign banner for `title::read` / Work tab auto-switching).
//!
//! Coordinates are expressed in `guide::REF_WIDTH` x `guide::REF_HEIGHT` (1920x1080)
//! reference space and projected/unprojected via `guide::Viewport` and `screen::Anchor`.

use image::RgbImage;

use crate::{
    campaign,
    glyph::{self, Blob, Fonts, bank::Bank},
    guide::{Area as RefArea, Viewport},
    screen::Anchor,
    scrimmage::{self, StageButtonBounds},
    student::Area,
    title,
};

/// Top-left title string of 任務 (Mission) screens.
pub const TITLE: &str = "任務";

/// Screen name reported by `campaign::read` when a Normal mission campaign is active.
pub const NORMAL_SCREEN: &str = "任務 Normal";

/// Selected difficulty tab on the 任務 (Mission) screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionTab {
    Normal,
    Hard,
}

/// One visible stage row on the 任務 (Mission) screen.
#[derive(Debug, Clone, PartialEq)]
pub struct VisibleStage {
    /// Area number parsed from the row's stage label (e.g. `14` in `14-2`).
    pub area: u32,
    /// Stage index within the area (e.g. `2` in `14-2`).
    pub stage: u32,
    /// Stage name formatted as `"{area}-{stage}"` (matching `work::Mission::name`).
    pub name: String,
    /// Slanted sky-cyan `入場` button rectangle in 1920x1080 reference coordinates
    /// `(mid_left, top, mid_right, bottom)` (`Anchor::Middle`).
    pub enter_button: RefArea,
}

/// Observed state of a 任務 (Mission) screen.
#[derive(Debug, Clone, PartialEq)]
pub struct MissionSeen {
    /// Currently displayed area number (e.g. `14` for `Area 14`).
    pub area: u32,
    /// Currently selected difficulty tab (`Normal` or `Hard`).
    pub tab: MissionTab,
    /// Visible stage rows ordered top-to-bottom.
    pub stages: Vec<VisibleStage>,
}

/// Center of the left `<` area-navigation arrow in 1920x1080 reference coordinates
/// (`Anchor::Middle`), measured on `title-ninmu-normal-2370.png` (2370x1333):
/// raw `(57, 626)-(105, 700)` -> ref `(46.2, 507.2)-(85.9, 568.0)`, center `(66.0, 537.6)`.
pub const LEFT_ARROW_AT: (f32, f32) = (66.0, 537.6);

/// Center of the right `>` area-navigation arrow in 1920x1080 reference coordinates
/// (`Anchor::Middle`), measured on `title-ninmu-normal-2370.png` (2370x1333):
/// raw `(2270, 626)-(2318, 700)` -> ref `(1839.0, 507.2)-(1878.7, 568.0)`, center `(1858.8, 537.6)`.
pub const RIGHT_ARROW_AT: (f32, f32) = (1858.8, 537.6);

/// Center of the upward scroll-seek panel above the right-hand mission stage list in 1920x1080
/// reference coordinates (`Anchor::Middle`), horizontally centered over `RIGHT_PANEL_REGION`
/// (`x ≈ 1001..1799`), below the top resource bar (`y <= 85`), and above the `Normal`/`Hard`
/// tab bar (`y >= 196`).
pub const UP_SEEK_AT: (f32, f32) = (1400.0, 138.0);

/// Center of the downward scroll-seek panel below the right-hand mission stage list in 1920x1080
/// reference coordinates (`Anchor::Middle`), horizontally centered over `RIGHT_PANEL_REGION`
/// (`x ≈ 1001..1799`), below the stage list viewport (`y <= 942`), and clear of the bottom edge.
pub const DOWN_SEEK_AT: (f32, f32) = (1400.0, 1004.0);

/// Left-panel `Area N` white rounded badge region kept by `mask_fixture`, measured on
/// `title-ninmu-normal-2370.png`: raw `(195, 270)-(334, 409)` -> units
/// `x: (0.1463, 0.2513), y: (0.2026, 0.3076)`.
pub const AREA_BADGE_REGION: Area = Area {
    from_right: false,
    x: (0.140, 0.260),
    y: (0.195, 0.315),
    anchor: Anchor::Middle,
};

/// Right-hand mission panel region kept by `mask_fixture` (covers the `Normal`/`Hard` tabs
/// and the entire scrollable stage list), measured on `title-ninmu-normal-2370.png`:
/// raw `(1236, 242)-(2220, 1158)` -> units `x: (0.9272, 1.6662), y: (0.1815, 0.8695)`.
pub const RIGHT_PANEL_REGION: Area = Area {
    from_right: false,
    x: (0.920, 1.675),
    y: (0.175, 0.875),
    anchor: Anchor::Middle,
};

/// Left `<` arrow region kept by `mask_fixture` for overlay alignment verification.
pub const LEFT_ARROW_REGION: Area = Area {
    from_right: false,
    x: (0.035, 0.090),
    y: (0.460, 0.535),
    anchor: Anchor::Middle,
};

/// Right `>` arrow region kept by `mask_fixture` for overlay alignment verification.
pub const RIGHT_ARROW_REGION: Area = Area {
    from_right: false,
    x: (1.695, 1.750),
    y: (0.460, 0.535),
    anchor: Anchor::Middle,
};

/// Interior sample rectangle for the `Normal` tab (clear of outer rounded corners and the
/// slanted divider at `x ≈ 1393..1406`), measured on `title-ninmu-normal-2370.png`.
const NORMAL_TAB_BOX: RefArea = (1045.0, 208.0, 1365.0, 270.0);

/// Interior sample rectangle for the `Hard` tab (symmetric with `NORMAL_TAB_BOX`).
const HARD_TAB_BOX: RefArea = (1435.0, 208.0, 1755.0, 270.0);

/// Interior white background check box for the left `Area N` badge.
/// Measured on `title-ninmu-normal-2370.png`: badge spans `(158.0, 218.8)-(271.4, 332.2)`.
const AREA_BADGE_BOX: RefArea = (166.0, 226.0, 264.0, 318.0);

/// Digit search box for the area number inside the `Area N` badge, strictly below the
/// `"Area"` caption (`y <= 262.5`) and above the badge's bottom shadow (`y >= 321`).
const AREA_NUMBER_BOX: RefArea = (172.0, 266.0, 258.0, 318.0);

/// Scrollable stage list `入場` button bounds in 1920x1080 reference coordinates.
/// Measured on `title-ninmu-normal-2370.png`: buttons sit at `x: 1590..1762` (width ~160,
/// height ~94) inside the list viewport `y: 285..942`.
const STAGE_BTN_BOUNDS: StageButtonBounds = StageButtonBounds {
    x_min: 1530.0,
    x_max: 1800.0,
    y_min: 285.0,
    y_max: 942.0,
    min_w: 120.0,
    max_w: 205.0,
    min_h: 68.0,
    max_h: 125.0,
    aspect_min: 1.20,
    aspect_max: 2.60,
    anchor: Anchor::Middle,
};

/// Horizontal reference span of the stage label (`"14-2"`) on each stage row, measured on
/// `title-ninmu-normal-2370.png`: `"14-2"` spans `x = 1042.6..1122.0` inside card left `1018.3`
/// and divider/title start `>= 1150`.
const STAGE_LABEL_X_MIN: f32 = 1024.0;
const STAGE_LABEL_X_MAX: f32 = 1138.0;

/// Vertical offsets from a stage row's `入場` button top to the stage label search band.
/// Measured on `title-ninmu-normal-2370.png`: digits span `btn_top + 13.0 .. btn_top + 44.6`,
/// cleanly above the 3 stars starting at `btn_top + 52`.
const STAGE_LABEL_TOP_OFFSET: f32 = 6.0;
const STAGE_LABEL_BOT_OFFSET: f32 = 51.0;

/// Minimum colour-share thresholds for Normal/Hard tab verification (also rejects dimmed
/// screens when a stage-entry modal popup is open).
const TAB_NAVY_MIN: f32 = 0.55;
const TAB_YELLOW_MIN: f32 = 0.010;
const TAB_WHITE_MIN: f32 = 0.55;
const TAB_OTHER_NAVY_MAX: f32 = 0.15;
const TAB_SELECTED_WHITE_MAX: f32 = 0.15;
const AREA_BADGE_WHITE_MIN: f32 = 0.55;

/// Screen areas inspected by mission recognition (and preserved by `mask_fixture`), including
/// `campaign` areas so masked mission fixtures remain valid for `tests/it/titles.rs`.
pub fn areas() -> Vec<Area> {
    let mut out = vec![title::AREA, campaign::LABEL_AREA];
    out.extend(campaign::TEXTS.iter().map(|t| campaign::text_area(t.to)));
    out.extend([
        AREA_BADGE_REGION,
        RIGHT_PANEL_REGION,
        LEFT_ARROW_REGION,
        RIGHT_ARROW_REGION,
    ]);
    out
}

/// Reads the 任務 (Mission) screen state from a normalized frame, first verifying that the
/// top-left title reads `"任務"`.
pub fn read(image: &RgbImage, glyphs: &Bank, fonts: &Fonts) -> Option<MissionSeen> {
    if title::read_raw(image, glyphs) != Some(TITLE) {
        return None;
    }
    read_after_title(image, fonts)
}

/// Reads the 任務 (Mission) screen state from a normalized frame whose top-left title has
/// already been verified as `"任務"`.
pub fn read_after_title(image: &RgbImage, fonts: &Fonts) -> Option<MissionSeen> {
    let tab = detect_tab(image)?;
    let area = read_area_number(image, fonts)?;
    let stages = detect_stage_rows(image, fonts, area);
    Some(MissionSeen { area, tab, stages })
}

/// Luminance of an RGB pixel (Rec. 601).
#[inline]
fn luma([r, g, b]: [u8; 3]) -> f32 {
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

/// Whether `c` is the bright off-white background of an unselected tab, the `Area` badge, or
/// a stage row card.
#[inline]
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    r >= 215 && g >= 215 && b >= 215 && r.max(g).max(b) - r.min(g).min(b) <= 30
}

/// Whether `c` is the dark navy fill of a selected tab (`RGB(54, 74, 94)` on `Normal`).
#[inline]
fn is_tab_navy([r, g, b]: [u8; 3]) -> bool {
    r < 85 && g < 110 && b >= 55 && b > r + 10
}

/// Whether `c` is a crimson/red fill used by a selected `Hard` tab.
#[inline]
fn is_tab_hard_red([r, g, b]: [u8; 3]) -> bool {
    r >= 110 && r > g.saturating_add(30) && r > b.saturating_add(20)
}

/// Whether `c` is the bright yellow label text on the selected `Normal` tab.
#[inline]
fn is_tab_yellow([r, g, b]: [u8; 3]) -> bool {
    r >= 195 && g >= 165 && b <= 95 && r.saturating_sub(b) >= 110
}

/// Whether `c` is bright label ink on a selected `Hard` tab (yellow, coral/pink/red, or white).
#[inline]
fn is_tab_hard_label(c @ [r, g, b]: [u8; 3]) -> bool {
    is_tab_yellow(c)
        || is_card_white(c)
        || (r >= 180 && r > b.saturating_add(25) && r > g.saturating_add(15))
}

/// Whether `c` is the dark ink of the `Area N` and stage number (`14-2`) digits.
#[inline]
fn is_digit_ink(c: [u8; 3]) -> bool {
    luma(c) < 115.0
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

/// Detects whether the `Normal` or `Hard` tab is selected on the 任務 screen, returning
/// `None` if neither tab matches cleanly (e.g. dimmed modal dialog or non-mission screen).
pub fn detect_tab(image: &RgbImage) -> Option<MissionTab> {
    let vp = Viewport::new(image.width(), image.height())?;
    let normal_px = ref_to_px(&vp, NORMAL_TAB_BOX, Anchor::Middle)?;
    let hard_px = ref_to_px(&vp, HARD_TAB_BOX, Anchor::Middle)?;

    let normal_navy = area_share(image, normal_px, is_tab_navy);
    let normal_red = area_share(image, normal_px, is_tab_hard_red);
    let normal_yellow = area_share(image, normal_px, is_tab_yellow);
    let normal_white = area_share(image, normal_px, is_card_white);

    let hard_navy = area_share(image, hard_px, is_tab_navy);
    let hard_red = area_share(image, hard_px, is_tab_hard_red);
    let hard_label = area_share(image, hard_px, is_tab_hard_label);
    let hard_light_text = area_share(image, hard_px, |c| is_card_white(c) || is_tab_yellow(c));
    let hard_white = area_share(image, hard_px, is_card_white);

    let is_normal = normal_navy >= TAB_NAVY_MIN
        && normal_yellow >= TAB_YELLOW_MIN
        && normal_white <= TAB_SELECTED_WHITE_MAX
        && hard_white >= TAB_WHITE_MIN
        && hard_navy <= TAB_OTHER_NAVY_MAX
        && hard_red <= TAB_OTHER_NAVY_MAX;

    let hard_selected_fill = (hard_navy >= TAB_NAVY_MIN && hard_label >= TAB_YELLOW_MIN)
        || (hard_red >= TAB_NAVY_MIN && hard_light_text >= TAB_YELLOW_MIN);
    let is_hard = hard_selected_fill
        && hard_white <= TAB_SELECTED_WHITE_MAX
        && normal_white >= TAB_WHITE_MIN
        && normal_navy <= TAB_OTHER_NAVY_MAX
        && normal_red <= TAB_OTHER_NAVY_MAX;

    match (is_normal, is_hard) {
        (true, false) => Some(MissionTab::Normal),
        (false, true) => Some(MissionTab::Hard),
        _ => None,
    }
}

/// Reads the current Area number (`1..=99`) from the left-panel `Area N` white badge.
pub fn read_area_number(image: &RgbImage, fonts: &Fonts) -> Option<u32> {
    let vp = Viewport::new(image.width(), image.height())?;
    let badge_px = ref_to_px(&vp, AREA_BADGE_BOX, Anchor::Middle)?;
    if area_share(image, badge_px, is_card_white) < AREA_BADGE_WHITE_MIN {
        return None;
    }
    let rect = ref_to_px(&vp, AREA_NUMBER_BOX, Anchor::Middle)?;
    let (mask, width, height) = glyph::mask(image, rect, is_digit_ink, 0.0);
    let (mut blobs, on) = glyph::blobs(mask, width, height, false);
    blobs.retain(|b| b.top > 0 && b.bottom + 1 < height as u32);
    let tallest = blobs.iter().map(Blob::height).max().unwrap_or(0);
    if tallest < 10 {
        return None;
    }
    let min_h = (tallest as f32 * 0.65).round() as u32;
    let max_w = (tallest as f32 * 1.25).ceil() as u32;
    blobs.retain(|b| b.height() >= min_h && (b.right - b.left + 1) <= max_w);
    if blobs.is_empty() || blobs.len() > 2 {
        return None;
    }
    blobs.sort_by_key(|b| b.left);
    let mut digits = String::with_capacity(blobs.len());
    for blob in &blobs {
        let shape = glyph::normalized(&on, width, height, blob);
        let ch = recognize_upright_digit(fonts, &shape)?;
        digits.push(ch);
    }
    let area: u32 = digits.parse().ok()?;
    (1..=99).contains(&area).then_some(area)
}

/// Recognizes one upright bold digit glyph using the embedded `digits` font (falling back to
/// `price` only when `digits` is borderline).
fn recognize_upright_digit(fonts: &Fonts, shape: &[f32]) -> Option<char> {
    fonts
        .character_among("digits", shape, |c| c.is_ascii_digit())
        .or_else(|| fonts.character_among("price", shape, |c| c.is_ascii_digit()))
}

/// Dynamically detects visible stage rows in the right-hand scrollable list panel, pairing
/// each detected `入場` button with the parsed `<area>-<stage>` label on its left.
pub fn detect_stage_rows(image: &RgbImage, fonts: &Fonts, expected_area: u32) -> Vec<VisibleStage> {
    let Some(vp) = Viewport::new(image.width(), image.height()) else {
        return Vec::new();
    };
    let buttons = detect_enter_buttons(image, &vp);
    let mut rows = Vec::with_capacity(buttons.len());
    for enter_button in buttons {
        let Some((area, stage)) = read_stage_label(image, &vp, fonts, enter_button) else {
            continue;
        };
        if area != expected_area {
            continue;
        }
        rows.push(VisibleStage {
            area,
            stage,
            name: format!("{area}-{stage}"),
            enter_button,
        });
    }
    rows
}

/// Reads the `<area>-<stage>` label to the left of `enter_button` in 1920x1080 space.
fn read_stage_label(
    image: &RgbImage,
    vp: &Viewport,
    fonts: &Fonts,
    enter_button: RefArea,
) -> Option<(u32, u32)> {
    let top = enter_button.1 + STAGE_LABEL_TOP_OFFSET;
    let bot = enter_button.1 + STAGE_LABEL_BOT_OFFSET;
    let rect = ref_to_px(
        vp,
        (STAGE_LABEL_X_MIN, top, STAGE_LABEL_X_MAX, bot),
        Anchor::Middle,
    )?;
    let (mask, width, height) = glyph::mask(image, rect, is_digit_ink, 0.0);
    let (mut blobs, on) = glyph::blobs(mask, width, height, false);
    // Reject any border-touching artifact (card frame, top clip boundary, or stars below).
    blobs.retain(|b| b.top > 0 && b.bottom + 1 < height as u32);
    let tallest = blobs.iter().map(Blob::height).max().unwrap_or(0);
    if tallest < 8 {
        return None;
    }

    // Separate tall digit blobs from the short middle `-` hyphen, also handling the case
    // where a digit's right crossbar (e.g. `4` in `14-2`) touches `-` at smaller widths.
    let digit_min_h = (tallest as f32 * 0.65).round() as u32;
    let mut tall_blobs: Vec<Blob> = Vec::new();
    let mut hyphen_x: Option<(u32, u32)> = None;

    blobs.sort_by_key(|b| b.left);
    for blob in blobs {
        let bh = blob.height();
        if bh >= digit_min_h {
            if let Some((digit_part, dash_part)) = split_attached_hyphen(&on, width, &blob, tallest)
            {
                tall_blobs.push(digit_part);
                if hyphen_x.is_none() {
                    hyphen_x = Some((dash_part.left, dash_part.right));
                }
            } else {
                tall_blobs.push(blob);
            }
        } else if is_hyphen_blob(&blob, tallest) {
            // Keep the first plausible hyphen; position relative to digits is validated below.
            if hyphen_x.is_none() {
                hyphen_x = Some((blob.left, blob.right));
            }
        }
    }

    if tall_blobs.len() < 2 || tall_blobs.len() > 4 {
        return None;
    }
    let (dash_l, dash_r) = hyphen_x?;
    let dash_cx = u32::midpoint(dash_l, dash_r);

    let max_digit_w = (tallest as f32 * 1.20).ceil() as u32;
    let mut area_str = String::new();
    let mut stage_str = String::new();
    for blob in &tall_blobs {
        if (blob.right - blob.left + 1) > max_digit_w {
            return None;
        }
        let shape = glyph::normalized(&on, width, height, blob);
        let ch = recognize_upright_digit(fonts, &shape)?;
        let cx = u32::midpoint(blob.left, blob.right);
        match cx.cmp(&dash_cx) {
            std::cmp::Ordering::Less => area_str.push(ch),
            std::cmp::Ordering::Greater => stage_str.push(ch),
            std::cmp::Ordering::Equal => return None,
        }
    }

    if area_str.is_empty() || stage_str.is_empty() {
        return None;
    }
    let area: u32 = area_str.parse().ok()?;
    let stage: u32 = stage_str.parse().ok()?;
    ((1..=99).contains(&area) && (1..=99).contains(&stage)).then_some((area, stage))
}

/// Whether `blob` is a short horizontal `-` dash between stage digits.
fn is_hyphen_blob(blob: &Blob, tallest: u32) -> bool {
    let bw = (blob.right - blob.left + 1) as f32;
    let bh = blob.height() as f32;
    let t = tallest as f32;
    bh >= 2.0 && bh <= t * 0.38 && bw >= bh * 1.1 && bw <= t * 0.65
}

/// Splits a tall digit blob that merged with a trailing `-` hyphen (notably `4-` on Area 4,
/// 14, 24 at smaller capture widths) into `(digit_blob, hyphen_blob)`.
fn split_attached_hyphen(
    on: &[bool],
    width: usize,
    blob: &Blob,
    tallest: u32,
) -> Option<(Blob, Blob)> {
    let bw = (blob.right - blob.left + 1) as f32;
    let t = tallest as f32;
    // A normal upright digit is <= 0.85 * tallest wide; a merged `4-` exceeds 0.95 * tallest.
    if bw < t * 0.92 {
        return None;
    }
    let mid_min_y = blob.top + ((t * 0.30).floor() as u32);
    let mid_max_y = blob.top + ((t * 0.80).ceil() as u32);
    let max_dash_col_h = ((t * 0.38).ceil() as u32).max(2);

    // Walk left from `blob.right` while every column has ink strictly inside the middle band
    // and shorter than `max_dash_col_h`.
    let mut split_x = blob.right + 1;
    let mut dash_top = u32::MAX;
    let mut dash_bot = 0u32;
    for x in (blob.left..=blob.right).rev() {
        let mut col_top = u32::MAX;
        let mut col_bot = 0u32;
        for y in blob.top..=blob.bottom {
            if on[y as usize * width + x as usize] {
                col_top = col_top.min(y);
                col_bot = col_bot.max(y);
            }
        }
        if col_top > col_bot {
            // Empty column inside bbox (unlikely for connected component, stop safely).
            break;
        }
        let col_h = col_bot - col_top + 1;
        if col_h <= max_dash_col_h && col_top >= mid_min_y && col_bot <= mid_max_y {
            split_x = x;
            dash_top = dash_top.min(col_top);
            dash_bot = dash_bot.max(col_bot);
        } else {
            break;
        }
    }

    if split_x <= blob.left + 2 || split_x > blob.right {
        return None;
    }
    let dash_w = (blob.right - split_x + 1) as f32;
    let digit_w = (split_x - blob.left) as f32;
    if dash_w < t * 0.20 || digit_w < t * 0.40 || dash_top > dash_bot {
        return None;
    }

    // Recompute tight vertical bounds of the remaining digit part.
    let digit_right = split_x - 1;
    let mut dig_top = u32::MAX;
    let mut dig_bot = 0u32;
    for y in blob.top..=blob.bottom {
        for x in blob.left..=digit_right {
            if on[y as usize * width + x as usize] {
                dig_top = dig_top.min(y);
                dig_bot = dig_bot.max(y);
            }
        }
    }
    if dig_top > dig_bot {
        return None;
    }
    let digit_blob = Blob {
        left: blob.left,
        right: digit_right,
        top: dig_top,
        bottom: dig_bot,
    };
    let dash_blob = Blob {
        left: split_x,
        right: blob.right,
        top: dash_top,
        bottom: dash_bot,
    };
    Some((digit_blob, dash_blob))
}

/// Dynamically detects slanted sky-cyan `入場` buttons in the right-hand stage list viewport,
/// returning their 1920x1080 slanted-midpoint rectangles ordered top-to-bottom.
fn detect_enter_buttons(image: &RgbImage, vp: &Viewport) -> Vec<RefArea> {
    scrimmage::detect_stage_buttons_in(image, vp, STAGE_BTN_BOUNDS)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{Rgb, imageops};

    use super::*;
    #[cfg(windows)]
    use crate::guide::{Direction, Mark, Role, Shape};
    use crate::{
        Recognizer, guide, screen, student,
        work::{Farm, FarmStage, NextStage},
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

    /// Swaps the Normal and Hard tab fills in memory (navy + yellow moved to Hard, white +
    /// dark ink moved to Normal) to construct an authentic Hard-tab test frame.
    fn make_hard_tab_frame(base: &RgbImage) -> RgbImage {
        let vp = Viewport::new(base.width(), base.height()).expect("valid viewport");
        let n = ref_to_px(&vp, NORMAL_TAB_BOX, Anchor::Middle).expect("normal box");
        let h = ref_to_px(&vp, HARD_TAB_BOX, Anchor::Middle).expect("hard box");
        let mut out = base.clone();
        let copy_w = (n.2 - n.0).min(h.2 - h.0);
        let copy_h = (n.3 - n.1).min(h.3 - h.1);
        for dy in 0..copy_h {
            for dx in 0..copy_w {
                let np = *base.get_pixel(n.0 + dx, n.1 + dy);
                let hp = *base.get_pixel(h.0 + dx, h.1 + dy);
                out.put_pixel(n.0 + dx, n.1 + dy, hp);
                out.put_pixel(h.0 + dx, h.1 + dy, np);
            }
        }
        out
    }

    /// Shifts the right-hand stage list viewport vertically by `dy_ref` (positive shifts down,
    /// negative shifts up) in 1920x1080 space to verify scroll tracking.
    fn shift_stage_list(base: &RgbImage, dy_ref: f32) -> RgbImage {
        let vp = Viewport::new(base.width(), base.height()).expect("valid viewport");
        let (x0, y0, x1, y1) =
            ref_to_px(&vp, (1010.0, 285.0, 1790.0, 940.0), Anchor::Middle).expect("list box");
        let dy_px = (dy_ref * vp.scale).round() as i32;
        let mut out = base.clone();
        let bg = Rgb([163, 189, 203]);
        for y in y0..y1 {
            let src_y = y as i32 - dy_px;
            for x in x0..x1 {
                let px = if src_y >= y0 as i32 && src_y < y1 as i32 {
                    *base.get_pixel(x, src_y as u32)
                } else {
                    bg
                };
                out.put_pixel(x, y, px);
            }
        }
        out
    }

    #[test]
    fn real_ninmu_normal_fixture_reads_area_tab_and_stages_across_widths() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/ninmu-normal.png"))
            .expect("ninmu-normal fixture opens")
            .to_rgb8();

        for width in [2370u32, 2222, 2100, 1920, 1760, 1600, 1550, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h = (raw.height() as f32 * width as f32 / raw.width() as f32).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled).into_owned();
            let seen = rec
                .read_mission(&norm)
                .unwrap_or_else(|| panic!("ninmu-normal should detect at width {width}"));
            assert_eq!(seen.area, 14, "Area 14 at width {width}");
            assert_eq!(seen.tab, MissionTab::Normal, "Normal tab at width {width}");
            let names: Vec<&str> = seen.stages.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(
                names,
                vec!["14-2", "14-3", "14-4", "14-5"],
                "visible stage rows at width {width}"
            );
            for (idx, stage) in seen.stages.iter().enumerate() {
                let (l, t, r, b) = stage.enter_button;
                assert!(
                    (1585.0..=1610.0).contains(&l)
                        && (1745.0..=1770.0).contains(&r)
                        && (r - l) >= 145.0
                        && (b - t) >= 85.0,
                    "width {width} row {idx} button bounds unexpected: {:?}",
                    stage.enter_button
                );
                if idx > 0 {
                    assert!(
                        seen.stages[idx - 1].enter_button.3 < t,
                        "stage buttons ordered top-to-bottom at width {width}"
                    );
                }
            }
        }
    }

    #[test]
    fn mission_recognition_works_without_active_campaign_banner() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let mut frame = open_norm("titles/ninmu-normal.png");
        // Black out the campaign banner completely (just like when no 2x campaign is active).
        for area in [
            campaign::LABEL_AREA,
            campaign::text_area(campaign::TEXTS[0].to),
        ] {
            let (x0, y0, x1, y1) = student::rect(&frame, area).expect("campaign area valid");
            for y in y0..y1 {
                for x in x0..x1 {
                    frame.put_pixel(x, y, Rgb([36, 47, 70]));
                }
            }
        }
        assert_eq!(
            rec.read_title(&frame),
            None,
            "title::read still returns None without a campaign (preserving existing contract)"
        );
        assert_eq!(
            rec.read_title_raw(&frame),
            Some(TITLE),
            "raw title still reads as 任務"
        );
        let seen = rec
            .read_mission(&frame)
            .expect("mission::read must still succeed without a campaign banner");
        assert_eq!(seen.area, 14);
        assert_eq!(seen.tab, MissionTab::Normal);
        assert_eq!(seen.stages.len(), 4);
    }

    #[test]
    fn hard_tab_is_detected_and_produces_no_overlay_marks() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/ninmu-normal.png");
        let hard_frame = make_hard_tab_frame(&base);
        let seen = rec
            .read_mission(&hard_frame)
            .expect("Hard tab frame still parses as MissionSeen");
        assert_eq!(seen.tab, MissionTab::Hard, "Hard tab detected");
        assert_eq!(seen.area, 14);

        let farm = Farm {
            multiplier: 2,
            runs: 10,
            ap: 100,
            stages: vec![FarmStage {
                name: "14-2".to_owned(),
                runs: 10,
                ap: 100,
                slots: vec!["帽子".to_owned()],
            }],
            next: vec![NextStage {
                name: "14-3".to_owned(),
                slots: vec!["靴".to_owned()],
            }],
        };
        assert!(
            guide::for_mission(&seen, Some(&farm), &[], true, &[]).is_empty(),
            "Hard tab with no equipment/hard-reservation data emits no stage marks"
        );

        // Hard tab variants: navy+coral text and crimson-red+white text must both detect as Hard,
        // while dimmed Hard frames must be rejected.
        let vp = Viewport::new(base.width(), base.height()).expect("viewport");
        let hard_px = ref_to_px(&vp, HARD_TAB_BOX, Anchor::Middle).expect("hard box");
        let mut navy_pink = hard_frame.clone();
        for y in hard_px.1..hard_px.3 {
            for x in hard_px.0..hard_px.2 {
                let p = navy_pink.get_pixel(x, y).0;
                if is_tab_yellow(p) {
                    navy_pink.put_pixel(x, y, image::Rgb([245, 92, 120]));
                }
            }
        }
        assert_eq!(detect_tab(&navy_pink), Some(MissionTab::Hard));

        let mut crimson_white = hard_frame.clone();
        for y in hard_px.1..hard_px.3 {
            for x in hard_px.0..hard_px.2 {
                let p = crimson_white.get_pixel(x, y).0;
                if is_tab_yellow(p) {
                    crimson_white.put_pixel(x, y, image::Rgb([248, 248, 250]));
                } else {
                    crimson_white.put_pixel(x, y, image::Rgb([196, 62, 78]));
                }
            }
        }
        assert_eq!(detect_tab(&crimson_white), Some(MissionTab::Hard));

        let mut dimmed_hard = crimson_white;
        for px in dimmed_hard.pixels_mut() {
            px.0 = [px.0[0] / 2, px.0[1] / 2, px.0[2] / 2];
        }
        assert_eq!(
            detect_tab(&dimmed_hard),
            None,
            "dimmed Hard modal must clear mission detection"
        );
    }

    #[test]
    fn scrolled_stage_list_tracks_shifted_enter_button_positions() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/ninmu-normal.png");
        let orig = rec.read_mission(&base).expect("base detects");

        // Scroll list upward by 60 reference pixels: 14-2..14-5 all stay inside the viewport
        // and every button shifts upward by ~60 ref px.
        let shifted_up = shift_stage_list(&base, -60.0);
        let seen_up = rec
            .read_mission(&shifted_up)
            .expect("scrolled-up frame detects");
        assert_eq!(seen_up.area, 14);
        assert_eq!(seen_up.tab, MissionTab::Normal);
        assert_eq!(
            seen_up
                .stages
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["14-2", "14-3", "14-4", "14-5"]
        );
        for (a, b) in orig.stages.iter().zip(&seen_up.stages) {
            let delta = a.enter_button.1 - b.enter_button.1;
            assert!(
                (delta - 60.0).abs() <= 3.0,
                "stage {} button should shift up by ~60 ref px, got {delta:.1}",
                a.name
            );
        }

        // Scroll list downward by 75 reference pixels: 14-5's button clips off the bottom
        // (remaining height ~47 < 68) while 14-2, 14-3, 14-4 remain cleanly detected and
        // shifted downward by ~75 ref px.
        let shifted_down = shift_stage_list(&base, 75.0);
        let seen_down = rec
            .read_mission(&shifted_down)
            .expect("scrolled-down frame detects");
        let names_down: Vec<&str> = seen_down.stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names_down, vec!["14-2", "14-3", "14-4"]);
        for (a, b) in orig.stages.iter().zip(&seen_down.stages) {
            let delta = b.enter_button.1 - a.enter_button.1;
            assert!(
                (delta - 75.0).abs() <= 3.0,
                "stage {} button should shift down by ~75 ref px, got {delta:.1}",
                a.name
            );
        }
    }

    #[test]
    fn dimmed_modal_and_non_mission_screens_are_rejected() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        // Dimmed mission screen (simulating a stage-entry modal popup).
        let base = open_norm("titles/ninmu-normal.png");
        let dimmed = RgbImage::from_fn(base.width(), base.height(), |x, y| {
            let [r, g, b] = base.get_pixel(x, y).0;
            Rgb([r / 2, g / 2, b / 2])
        });
        assert_eq!(
            rec.read_mission(&dimmed),
            None,
            "dimmed modal over mission screen must be rejected"
        );

        // Non-mission fixtures never match.
        for rel in [
            "titles/gakuen-koryukai.png",
            "titles/shimeitehai.png",
            "titles/tokubetsu.png",
            "titles/shop-normal.png",
            "other/home.png",
        ] {
            let img = open_norm(rel);
            assert_eq!(
                rec.read_mission(&img),
                None,
                "non-mission fixture {rel} must not read as mission"
            );
        }
    }

    #[cfg(windows)]
    fn count_changed_ref(base: &RgbImage, comp: &RgbImage, area: RefArea) -> usize {
        let vp = Viewport::new(base.width(), base.height()).expect("valid viewport");
        let (x0, y0, x1, y1) = ref_to_px(&vp, area, Anchor::Middle).expect("valid area");
        let mut changed = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if comp.get_pixel(x, y) != base.get_pixel(x, y) {
                    changed += 1;
                }
            }
        }
        changed
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_composites_normal_mission_marks_and_arrows() {
        use crate::live::{CaptureSource, GameWindowState, LiveObservation};
        use crate::overlay::OverlayState;

        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/ninmu-normal.png");
        let seen = rec.read_mission(&base).expect("mission fixture reads");
        let farm = Farm {
            multiplier: 2,
            runs: 0,
            ap: 0,
            stages: Vec::new(),
            next: ["14-2", "11-3", "28-1"]
                .into_iter()
                .map(|name| NextStage {
                    name: name.to_owned(),
                    slots: vec!["帽子".to_owned()],
                })
                .collect(),
        };
        let marks = guide::for_mission(&seen, Some(&farm), &[], true, &[]);
        assert_eq!(marks.len(), 3, "1 ranked frame (#1 14-2) + < + > arrows");
        assert!(matches!(
            (&marks[0], &marks[1], &marks[2]),
            (
                Mark::Frame {
                    rank: Some(1),
                    shape: Shape::Slanted,
                    role: Role::Pick,
                    ..
                },
                Mark::Arrow {
                    direction: Direction::Left,
                    ..
                },
                Mark::Arrow {
                    direction: Direction::Right,
                    ..
                },
            )
        ));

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
        let comp = state.compositor().composite(&base, &obs);
        assert!(comp.overlay_active, "Direct2D overlay compositing active");
        assert_ne!(comp.image, base, "composited frame paints mission marks");

        let btn = seen.stages[0].enter_button;
        assert!(
            count_changed_ref(
                &base,
                &comp.image,
                (btn.0 + 15.0, btn.1 - 6.0, btn.2 - 15.0, btn.1 + 6.0)
            ) > 80,
            "#1 ranked frame top border painted on 14-2 入場 button"
        );
        assert_eq!(
            count_changed_ref(
                &base,
                &comp.image,
                (btn.0 + 25.0, btn.1 + 25.0, btn.2 - 25.0, btn.3 - 25.0)
            ),
            0,
            "#1 ranked frame interior remains completely transparent"
        );
        assert!(
            count_changed_ref(&base, &comp.image, (30.0, 505.0, 100.0, 570.0)) > 150
                && count_changed_ref(&base, &comp.image, (35.0, 570.0, 240.0, 615.0)) > 300,
            "< arrow chevron and left-aligned label plate painted inside viewport"
        );
        assert!(
            count_changed_ref(&base, &comp.image, (1820.0, 505.0, 1895.0, 570.0)) > 150
                && count_changed_ref(&base, &comp.image, (1680.0, 570.0, 1890.0, 615.0)) > 300,
            "> arrow chevron and right-aligned label plate painted inside viewport"
        );
        let u = seen.stages[1].enter_button;
        assert_eq!(
            count_changed_ref(
                &base,
                &comp.image,
                (u.0 + 10.0, u.1 + 10.0, u.2 - 10.0, u.3 - 10.0)
            ),
            0,
            "unmarked stage 14-3 button remains unpainted"
        );
    }

    #[cfg(windows)]
    fn composite_overlay(base: &RgbImage, marks: Vec<Mark>) -> RgbImage {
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
        let comp = state.compositor().composite(base, &obs);
        assert!(comp.overlay_active, "Direct2D overlay compositing active");
        comp.image
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_composites_mission_vertical_scroll_seeks_without_overlap() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base = open_norm("titles/ninmu-normal.png");
        let scrolled = shift_stage_list(&base, 75.0);
        let seen = rec.read_mission(&scrolled).expect("scrolled mission reads");
        let names: Vec<&str> = seen.stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["14-2", "14-3", "14-4"], "visible 14-2..14-4");

        let farm = Farm {
            multiplier: 2,
            runs: 30,
            ap: 300,
            stages: ["12-2", "14-1", "14-3", "14-5", "16-1"]
                .into_iter()
                .map(|name| FarmStage {
                    name: name.to_owned(),
                    runs: 6,
                    ap: 60,
                    slots: vec!["帽子".to_owned()],
                })
                .collect(),
            next: Vec::new(),
        };
        let marks = guide::for_mission(&seen, Some(&farm), &[], true, &[]);
        assert_eq!(marks.len(), 5, "frame + Up/Down seeks + < / > arrows");
        let has_up = marks.iter().any(|m| {
            matches!(
                m,
                Mark::Seek {
                    direction: Direction::Up,
                    ..
                }
            )
        });
        let has_down = marks.iter().any(|m| {
            matches!(
                m,
                Mark::Seek {
                    direction: Direction::Down,
                    ..
                }
            )
        });
        assert!(has_up && has_down, "both Up and Down Mark::Seek emitted");

        let img = composite_overlay(&scrolled, marks);
        assert!(
            count_changed_ref(&scrolled, &img, (1280.0, 95.0, 1520.0, 185.0)) > 1500,
            "Up seek panel painted above Normal/Hard tab bar"
        );
        assert!(
            count_changed_ref(&scrolled, &img, (1280.0, 955.0, 1520.0, 1050.0)) > 1500,
            "Down seek panel painted below stage list"
        );
        assert_eq!(
            count_changed_ref(&scrolled, &img, (1010.0, 200.0, 1790.0, 274.0)),
            0,
            "Normal/Hard tab bar remains free of seek overlap"
        );
        let b3 = seen.stages[1].enter_button;
        assert_eq!(
            count_changed_ref(
                &scrolled,
                &img,
                (b3.0 + 25.0, b3.1 + 25.0, b3.2 - 25.0, b3.3 - 25.0)
            ),
            0,
            "framed 14-3 button interior remains transparent"
        );
        let b2 = seen.stages[0].enter_button;
        assert_eq!(
            count_changed_ref(
                &scrolled,
                &img,
                (b2.0 + 10.0, b2.1 + 10.0, b2.2 - 10.0, b2.3 - 10.0)
            ),
            0,
            "unmarked 14-2 button remains untouched"
        );
    }

    #[test]
    fn mission_enter_buttons_do_not_bleed_into_right_edge_cyan_background() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let mut frame = open_norm("titles/ninmu-normal.png");
        for y in 285..942 {
            for x in 1784..1850 {
                frame.put_pixel(x, y, Rgb([118, 214, 248]));
            }
        }
        let seen = rec
            .read_mission(&frame)
            .expect("mission still detects with cyan right background");
        assert_eq!(seen.stages.len(), 4);
        for stage in &seen.stages {
            let (l, _, r, _) = stage.enter_button;
            let w = r - l;
            assert!(
                (1588.0..=1608.0).contains(&l)
                    && (1748.0..=1768.0).contains(&r)
                    && (150.0..=170.0).contains(&w),
                "mission stage {} bled into right background: {:?} (w={w:.1})",
                stage.name,
                stage.enter_button
            );
        }
    }
}
