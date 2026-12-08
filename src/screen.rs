//! Which list the screen shows, and whether it is sorted the default way,
//! ascending ("デフォルト ≡↑").
//!
//! The list's order tells shared icons apart, so lists are only read while the
//! sort buttons show the default order. The buttons sit at a fixed distance from
//! the window's top right corner, and the screen's title ("アイテム", "装備") at
//! one from the top left, measured in card heights at any window size. They are
//! compared with `data/sort-default.png` and `data/title-*.png`, written by
//! `cargo run --example make_templates`.

use std::borrow::Cow;

use fast_image_resize as fr;
use image::{
    Rgb, RgbImage,
    imageops::{self, FilterType},
};

/// How large the game draws a screen: the height of a 16:9 window as wide as
/// the screen. A phone's screen is wider, a tablet's taller, and the game's
/// parts keep the size the width gives them, each kept to the top, the middle
/// or the bottom (see `Anchor`): the parts measured in window heights at 16:9
/// are measured in this. A window within a pixel of 16:9 keeps its height.
pub fn unit(width: u32, height: u32) -> f32 {
    let wide = width as f32 * 9.0 / 16.0;
    if (wide - height as f32).abs() < 1.0 {
        height as f32
    } else {
        wide
    }
}

/// Which edge a part of the screen keeps to where the screen is not 16:9 and
/// so shorter or taller than `unit` (measured on 2026-10-14 on a Pixel 9 against
/// a 16:9 window): the top bar and the lists to the top, the student screen's
/// panel to the middle, its name plate to the bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Top,
    Middle,
    Bottom,
}

impl Anchor {
    /// Where a 16:9 window's top lies for the parts kept to this edge, in a
    /// screen `height` tall drawn at `unit`.
    pub fn origin(self, height: u32, unit: f32) -> f32 {
        let spare = height as f32 - unit;
        match self {
            Anchor::Top => 0.0,
            Anchor::Middle => spare / 2.0,
            Anchor::Bottom => spare,
        }
    }
}

/// A part of the screen measured in card heights from a top corner: across
/// from `x.0` to `x.1` away from the left (or right) edge, down from `y.0` to
/// `y.1`, kept to `anchor`.
#[derive(Debug, Clone, Copy)]
pub struct Region {
    pub from_right: bool,
    pub x: (f32, f32),
    pub y: (f32, f32),
    pub anchor: Anchor,
}

pub const SORT_BUTTONS: Region = Region {
    from_right: true,
    x: (3.2, 0.4),
    y: (0.95, 1.42),
    anchor: Anchor::Top,
};
/// The title; below it the 4:3 screen draws a yellow underline (0.41 and down).
pub const TITLE: Region = Region {
    from_right: false,
    x: (1.0, 2.35),
    y: (0.06, 0.4),
    anchor: Anchor::Top,
};
/// The selected "基本情報" tab of the student screen, which has no cards: there
/// a card height is `STUDENT_UNIT` units (what it is on the lists).
pub const STUDENT_TAB: Region = Region {
    from_right: true,
    x: (6.47, 4.59),
    y: (1.24, 1.76),
    anchor: Anchor::Middle,
};
pub const STUDENT_UNIT: f32 = 165.0 / 1250.0;
/// The buttons may sit this far off (card heights), across and down.
const SLACK: (f32, f32) = (0.15, 0.06);
/// Height of the compared picture of the sort buttons, in pixels.
pub const HEIGHT: u32 = 24;
/// Height of the compared picture of a title: telling "アイテム" from "装備"
/// needs less detail, and the search over sizes and positions costs less.
pub const TITLE_HEIGHT: u32 = 12;
/// Least similarity of the buttons to the default order's.
const MATCH: f32 = 0.85;
/// The direction button ("≡↑") starts at this share of the template's width.
const DIRECTION_FROM: f32 = 0.77;
/// Card heights off by these factors are tried too (exact match tried first for early exit).
const SIZES: [f32; 5] = [1.0, 0.97, 1.03, 0.94, 1.06];
/// The title scales a little differently from the cards between window shapes
/// (measured 10% between 16:9 and 4:3).
const TITLE_SIZES: [f32; 5] = [1.0, 0.94, 1.06, 0.88, 1.12];
/// Least similarity of a title, and its least lead over the other titles.
/// Measured on 2026-10-12: a list's own title 0.92 to 0.99, the other's 0.27 to 0.43.
pub const TITLE_MATCH: f32 = 0.8;
const TITLE_LEAD: f32 = 0.1;

/// Resizes the cropped rectangle `(x0, y0, cw, ch)` of `image` to `(dst_w, dst_h)` with
/// SIMD bilinear convolution (`fast_image_resize`), avoiding an intermediate crop copy.
fn crop_resize_rgb(
    image: &RgbImage,
    (x0, y0, cw, ch): (u32, u32, u32, u32),
    (dst_w, dst_h): (u32, u32),
) -> Option<RgbImage> {
    if cw == 0 || ch == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    thread_local! {
        static RESIZER: std::cell::RefCell<fr::Resizer> = std::cell::RefCell::new(fr::Resizer::new());
    }
    let source = fr::images::ImageRef::new(
        image.width(),
        image.height(),
        image.as_raw(),
        fr::PixelType::U8x3,
    )
    .ok()?;
    let mut scaled = fr::images::Image::new(dst_w, dst_h, fr::PixelType::U8x3);
    let options = fr::ResizeOptions::new()
        .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Bilinear))
        .crop(f64::from(x0), f64::from(y0), f64::from(cw), f64::from(ch));
    RESIZER.with(|resizer| {
        resizer
            .borrow_mut()
            .resize(&source, &mut scaled, &options)
            .expect("the same pixel type in and out");
    });
    RgbImage::from_raw(dst_w, dst_h, scaled.into_vec())
}

type RegionBounds = ((u32, u32, u32, u32), (u32, u32));

/// Computes the source crop rectangle `(x0, y0, cw, ch)` and destination size `(dst_w, dst_h)`
/// for `region` at `card_height` with `slack`, resampled to `height` pixels tall.
fn region_bounds(
    image: &RgbImage,
    card_height: u32,
    region: Region,
    slack: (f32, f32),
    height: u32,
) -> Option<RegionBounds> {
    let unit = card_height as f32;
    if unit <= 0.0 {
        return None;
    }
    let scale = height as f32 / ((region.y.1 - region.y.0) * unit);
    let width = image.width() as f32;
    let (x0, x1) = if region.from_right {
        (
            width - (region.x.0 + slack.0) * unit,
            width - (region.x.1 - slack.0) * unit,
        )
    } else {
        ((region.x.0 - slack.0) * unit, (region.x.1 + slack.0) * unit)
    };
    let origin = region
        .anchor
        .origin(image.height(), self::unit(image.width(), image.height()));
    let y0 = origin + (region.y.0 - slack.1) * unit;
    let y1 = origin + (region.y.1 + slack.1) * unit;
    if x0 < 0.0 || y0 < 0.0 || x1 > width || y1 > image.height() as f32 {
        return None;
    }
    let (cw, ch) = ((x1 - x0) as u32, (y1 - y0) as u32);
    let (dst_w, dst_h) = (
        ((x1 - x0) * scale).round() as u32,
        ((y1 - y0) * scale).round() as u32,
    );
    if cw == 0 || ch == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    Some(((x0 as u32, y0 as u32, cw, ch), (dst_w, dst_h)))
}

/// The `region`, resampled to `height` pixels tall, with `slack` card heights
/// around it.
pub fn crop(
    image: &RgbImage,
    card_height: u32,
    region: Region,
    slack: (f32, f32),
    height: u32,
) -> Option<RgbImage> {
    let (src_rect, dst_size) = region_bounds(image, card_height, region, slack, height)?;
    crop_resize_rgb(image, src_rect, dst_size)
}

/// The top bar's white starts this share of the game's width in (right of
/// the back button) and runs to its right end, at `BAR_ROW` window heights
/// down, over the bar's icons.
const BAR_START: f32 = 163.0 / 2222.0;
const BAR_ROW: f32 = 0.003;
/// The bar's white, and the least share of the window it spans.
const BAR_WHITE: u32 = 235;
const BAR_SPAN: f32 = 0.5;
/// Insets narrower than this share of the window are a pixel of the bar's
/// soft ends, not a phone's.
const INSET_SLACK: f32 = 0.01;

/// The columns `(left, right)` the game draws its screens in: all of a window,
/// a phone's safe area short of its rounded corners and camera, as far in on
/// either side. The top bar's white starts a set share of the safe area's
/// width in from its left end, which tells the inset. (The bar runs past the
/// safe area's right end: measured on 2026-10-14 on a Pixel 9, the student
/// panel's parts lie as at 16:9 in 2082 columns from 170 or so, the bar's
/// white runs to 2263.) A screen without the bar keeps it all, and so does one
/// no wider than 16:9, which the game fills.
pub fn safe_area(image: &RgbImage) -> (u32, u32) {
    let (width, height) = image.dimensions();
    if u64::from(width) * 9 <= u64::from(height) * 16 {
        return (0, width);
    }
    let row = (BAR_ROW * height as f32).round() as u32;
    let Some((start, _)) = bar((0..width).map(|x| image.get_pixel(x, row))) else {
        return (0, width);
    };
    let span = width as f32;
    let inset = (start as f32 - BAR_START * span) / (1.0 - 2.0 * BAR_START);
    if inset <= INSET_SLACK * span {
        return (0, width);
    }
    let inset = inset.round() as u32;
    (inset, width - inset)
}

/// The top bar's white along `line`, where it runs over `BAR_SPAN` of it: its
/// longest run, `(start, end)`.
fn bar<'a>(line: impl ExactSizeIterator<Item = &'a Rgb<u8>>) -> Option<(u32, u32)> {
    let length = line.len();
    let white = |p: &Rgb<u8>| {
        let [r, g, b] = p.0;
        (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000 > BAR_WHITE
    };
    let mut longest: Option<(u32, u32)> = None;
    let mut from = None;
    for (at, lit) in line.map(white).chain([false]).enumerate() {
        let at = at as u32;
        match (lit, from) {
            (true, None) => from = Some(at),
            (false, Some(start)) => {
                if longest.is_none_or(|(a, b)| at - start > b - a) {
                    longest = Some((start, at));
                }
                from = None;
            }
            _ => {}
        }
    }
    longest.filter(|(a, b)| (b - a) as f32 >= BAR_SPAN * length as f32)
}

/// Which way to turn a frame that came upright back to the game's landscape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    Clockwise,
    Counterclockwise,
}

impl Turn {
    pub fn apply(self, image: &RgbImage) -> RgbImage {
        match self {
            Self::Clockwise => imageops::rotate90(image),
            Self::Counterclockwise => imageops::rotate270(image),
        }
    }
}

/// How to turn a frame that came upright (a phone held sideways may send its
/// screen so), the top bar along one side; `None` for one in landscape or with
/// no bar to tell.
pub fn turn(image: &RgbImage) -> Option<Turn> {
    let (width, height) = image.dimensions();
    if width >= height {
        return None;
    }
    let side = (BAR_ROW * width as f32).round() as u32;
    let column = |x: u32| bar((0..height).map(|y| image.get_pixel(x, y))).is_some();
    if column(side) {
        Some(Turn::Clockwise)
    } else if column(width - 1 - side) {
        Some(Turn::Counterclockwise)
    } else {
        None
    }
}

/// The brightest a border's pixels may be to be cut off (black, with the
/// codec's noise over it).
const BORDER_DARK: u8 = 24;

/// The frame without the black borders a sender boxed it in; one mostly black
/// (a loading screen) as it is.
pub fn trim(image: &RgbImage) -> Cow<'_, RgbImage> {
    let (width, height) = image.dimensions();
    let dark = |x: u32, y: u32| image.get_pixel(x, y).0.iter().all(|&c| c <= BORDER_DARK);
    let row = |y: u32| (0..width).all(|x| dark(x, y));
    let column = |x: u32| (0..height).all(|y| dark(x, y));
    let Some(top) = (0..height).find(|&y| !row(y)) else {
        return Cow::Borrowed(image);
    };
    let bottom = (0..height)
        .rev()
        .find(|&y| !row(y))
        .map_or(height, |y| y + 1);
    let left = (0..width).find(|&x| !column(x)).unwrap_or(0);
    let right = (0..width)
        .rev()
        .find(|&x| !column(x))
        .map_or(width, |x| x + 1);
    let (kept_width, kept_height) = (right - left, bottom - top);
    // A screen sent upright into a wide stream keeps a quarter of it or so.
    if u64::from(kept_width) * u64::from(kept_height) * 8 < u64::from(width) * u64::from(height)
        || (kept_width, kept_height) == (width, height)
    {
        return Cow::Borrowed(image);
    }
    Cow::Owned(imageops::crop_imm(image, left, top, kept_width, kept_height).to_image())
}

/// The widths the glyph banks are built at, with references of their own drawn
/// from the fixtures scaled to each: a Full HD screen, a window on one (about
/// 1800 wide filling it, about 1600 by default), and 1500. A wider screen is
/// scaled down to Full HD, `1280..1500` screens stay unscaled (`1:1`, see
/// `normalize`), and `< SMALLEST` (`1280`) screens are rejected (`too_small`).
pub const WIDTHS: [u32; 4] = [1920, 1760, 1600, 1500];

/// The width of a 16:9 window drawing the game's parts as large as `image`.
pub fn drawn_width(image: &RgbImage) -> f32 {
    unit(image.width(), image.height()) * 16.0 / 9.0
}

/// The least drawn width a screen is read at: the default 1280x960 client area of PC 4:3 mode
/// (and 1280x720 16:9). Screens narrower than 1500 wide are read at 1:1 without upscaling.
pub const SMALLEST: f32 = 1280.0;

/// Whether `image` draws the game's parts too small to read: its safe area
/// (see `safe_area`) before it is scaled to a width read at. An upright screen
/// is no game's (the game is drawn sideways only), small or not.
pub fn too_small(image: &RgbImage) -> bool {
    let (left, right) = safe_area(image);
    image.width() > image.height() && unit(right - left, image.height()) * 16.0 / 9.0 < SMALLEST
}

/// The width among `WIDTHS` a screen drawing the game `width` wide is read
/// at: the widest no wider than it (a screen is scaled down to it, never up),
/// or else the narrowest.
pub fn width_read_at(width: f32) -> u32 {
    WIDTHS
        .into_iter()
        .filter(|&w| w as f32 <= width)
        .max()
        .unwrap_or(WIDTHS[WIDTHS.len() - 1])
}

/// The frame as the game lays it out (a phone's safe area, see `safe_area`),
/// scaled down to the width it is read at (`width_read_at`): the letters'
/// shapes vary with a pixel's difference in size, and the references are
/// drawn at `WIDTHS` alone. Measured on 2026-10-15 over the student fixtures
/// drawn at widths from 1560 to 2200: read as they are, a field in four to
/// one in three went unread between the widths read and a level "55" read
/// "5"; scaled down, none read wrong and at most a field in seven unread.
/// Near a width read the screen is scaled sharply (Catmull-Rom; smoothly, a
/// bond "34" read "31" from 1550, "42" "12" from 1520), farther down smoothly
/// (`SMOOTH_FROM`, as the references are drawn; sharply, 8 of the 42 student
/// fixtures were not named from 2222, 1 smoothly, and a Pixel 9's stream
/// drawing the game 2080 wide read its weapon's level in 5 of 11 screens, 11
/// smoothly).
pub fn normalize(image: &RgbImage) -> Cow<'_, RgbImage> {
    let (left, right) = safe_area(image);
    let across = right - left;
    let width = width_read_at(across as f32).min(across);
    if (left, right) == (0, width) {
        return Cow::Borrowed(image);
    }
    if width == across {
        return Cow::Owned(imageops::crop_imm(image, left, 0, across, image.height()).to_image());
    }
    let height = (image.height() as f32 * width as f32 / across as f32).round() as u32;
    if across as f32 > width as f32 * SMOOTH_FROM {
        Cow::Owned(smoothly(image, left, across, (width, height)))
    } else {
        let area = imageops::crop_imm(image, left, 0, across, image.height());
        Cow::Owned(imageops::resize(
            &*area,
            width,
            height,
            FilterType::CatmullRom,
        ))
    }
}

/// `image`'s columns from `left`, `across` wide, scaled down smoothly to `size`, as `image`'s own
/// Triangle filter does within one level, with SIMD (`fast_image_resize`): 3 to 5 ms a frame of
/// 2372×1372 to 1920 wide where `image`'s resize took 31 to 42 ms (2026-11-07). Sharp scaling stays
/// with `image` (see `normalize`): `fast_image_resize` rounds between its passes, which clips
/// Catmull-Rom's overshoot (up to 4 levels off), and the student fields read at 1520 and 1780 wide
/// went unread 12 more times each in the sweep of the fixtures. Smoothly, the sweep (37 widths from
/// 1500 to 2220) read no field wrong and left 354 unread where 353 were; the user took that for the
/// speed (2026-11-07 「はい、その形で出してください」).
fn smoothly(image: &RgbImage, left: u32, across: u32, (width, height): (u32, u32)) -> RgbImage {
    thread_local! {
        static RESIZER: std::cell::RefCell<fr::Resizer> = std::cell::RefCell::new(fr::Resizer::new());
    }
    let source = fr::images::ImageRef::new(
        image.width(),
        image.height(),
        image.as_raw(),
        fr::PixelType::U8x3,
    )
    .expect("an RgbImage's buffer is its size in RGB");
    let mut scaled = fr::images::Image::new(width, height, fr::PixelType::U8x3);
    let options = fr::ResizeOptions::new()
        .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Bilinear))
        .crop(
            f64::from(left),
            0.0,
            f64::from(across),
            f64::from(image.height()),
        );
    RESIZER.with(|resizer| {
        resizer
            .borrow_mut()
            .resize(&source, &mut scaled, &options)
            .expect("the same pixel type in and out");
    });
    RgbImage::from_raw(width, height, scaled.into_vec()).expect("the buffer is the size asked")
}

/// A screen this many times as wide as the width it is read at, or more, is
/// scaled down smoothly (see `normalize`): a Pixel 9's 2080 to 2086 columns
/// to 1920 are 1.083 times or more, while a shop drawn 1700 wide (1.0625
/// times 1600) read 70 of its 106 offers smoothly.
const SMOOTH_FROM: f32 = 1.075;

/// A zero-mean, unit-L2-norm RGB template for fast sliding-window NCC.
pub struct PreparedTemplate {
    width: u32,
    height: u32,
    /// Number of scalar channel values (`width * height * 3`).
    n: f64,
    /// Zero-mean, unit-L2-norm values in row-major RGB order; empty if degenerate.
    data: Vec<f32>,
}

impl PreparedTemplate {
    /// Builds a normalized template from columns `columns` of `image`.
    pub fn from_columns(image: &RgbImage, columns: std::ops::Range<u32>) -> Self {
        let (col_w, h) = (columns.end.saturating_sub(columns.start), image.height());
        let len = (col_w * h * 3) as usize;
        let mut raw = Vec::with_capacity(len);
        let (mut sum, mut sum_sq) = (0.0f64, 0.0f64);
        let src = image.as_raw();
        let stride = image.width() as usize * 3;
        let c0 = columns.start as usize * 3;
        let c1 = columns.end as usize * 3;
        for y in 0..h as usize {
            for &b in &src[y * stride + c0..y * stride + c1] {
                let v = f64::from(b);
                raw.push(f32::from(b));
                sum += v;
                sum_sq += v * v;
            }
        }
        let n = len as f64;
        let var = sum_sq - sum * sum / n.max(1.0);
        if len == 0 || var <= 0.0 {
            return Self {
                width: col_w,
                height: h,
                n,
                data: Vec::new(),
            };
        }
        let mean = (sum / n) as f32;
        let inv_std = (1.0 / var.sqrt()) as f32;
        for v in &mut raw {
            *v = (*v - mean) * inv_std;
        }
        Self {
            width: col_w,
            height: h,
            n,
            data: raw,
        }
    }

    /// Builds a normalized template from the entire `image`.
    pub fn new(image: &RgbImage) -> Self {
        Self::from_columns(image, 0..image.width())
    }
}

/// Precomputed sort-button template split into the sort name and direction arrow.
pub struct PreparedSort {
    total_width: u32,
    height: u32,
    split: u32,
    name: PreparedTemplate,
    direction: PreparedTemplate,
}

impl PreparedSort {
    pub fn new(template: &RgbImage) -> Self {
        let split = (template.width() as f32 * DIRECTION_FROM) as u32;
        Self {
            total_width: template.width(),
            height: template.height(),
            split,
            name: PreparedTemplate::from_columns(template, 0..split),
            direction: PreparedTemplate::from_columns(template, split..template.width()),
        }
    }
}

/// Resized search area with float pixels and 2D integral tables for O(1) patch variance.
struct AreaStats {
    width: u32,
    height: u32,
    pixels: Vec<f32>,
    /// Integral table of `r + g + b` over `(width + 1) * (height + 1)`.
    sum_i: Vec<f64>,
    /// Integral table of `r^2 + g^2 + b^2` over `(width + 1) * (height + 1)`.
    sum_ii: Vec<f64>,
}

impl AreaStats {
    /// Directly crops and area-averages `region` into float pixels + 2D integral tables
    /// without intermediate image allocations or convolution-table rebuilds.
    fn from_region(
        image: &RgbImage,
        card_height: u32,
        region: Region,
        slack: (f32, f32),
        height: u32,
    ) -> Option<Self> {
        let ((x0, y0, cw, ch), (dst_w, dst_h)) =
            region_bounds(image, card_height, region, slack, height)?;
        let (wu, hu) = (dst_w as usize, dst_h as usize);
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let mut pixels = Vec::with_capacity(wu * hu * 3);
        let iw = wu + 1;
        let mut sum_i = vec![0.0f64; iw * (hu + 1)];
        let mut sum_ii = vec![0.0f64; iw * (hu + 1)];

        // Precompute source X ranges [sx0, sx1) for each output column.
        let mut x_ranges = Vec::with_capacity(wu);
        let x_scale = cw as f32 / dst_w as f32;
        let x_max = (x0 + cw) as usize;
        for dx in 0..wu {
            let a = x0 as usize + (dx as f32 * x_scale) as usize;
            let b = (x0 as usize + (((dx + 1) as f32 * x_scale).ceil() as usize))
                .max(a + 1)
                .min(x_max);
            x_ranges.push((a, b));
        }

        let y_scale = ch as f32 / dst_h as f32;
        let y_max = (y0 + ch) as usize;
        for dy in 0..hu {
            let sy0 = y0 as usize + (dy as f32 * y_scale) as usize;
            let sy1 = (y0 as usize + (((dy + 1) as f32 * y_scale).ceil() as usize))
                .max(sy0 + 1)
                .min(y_max);
            let rows_n = (sy1 - sy0) as u32;
            let mut row_i = 0.0f64;
            let mut row_ii = 0.0f64;
            let prev = dy * iw;
            let curr = (dy + 1) * iw;
            for (dx, &(sx0, sx1)) in x_ranges.iter().enumerate() {
                let (mut sr, mut sg, mut sb) = (0u32, 0u32, 0u32);
                for sy in sy0..sy1 {
                    let slice = &raw[sy * stride + sx0 * 3..sy * stride + sx1 * 3];
                    for &[r, g, b] in slice.as_chunks::<3>().0 {
                        sr += u32::from(r);
                        sg += u32::from(g);
                        sb += u32::from(b);
                    }
                }
                let inv = 1.0 / (rows_n * (sx1 - sx0) as u32) as f32;
                let (r, g, b) = (sr as f32 * inv, sg as f32 * inv, sb as f32 * inv);
                pixels.push(r);
                pixels.push(g);
                pixels.push(b);
                let (rf, gf, bf) = (f64::from(r), f64::from(g), f64::from(b));
                row_i += rf + gf + bf;
                row_ii += rf * rf + gf * gf + bf * bf;
                sum_i[curr + dx + 1] = sum_i[prev + dx + 1] + row_i;
                sum_ii[curr + dx + 1] = sum_ii[prev + dx + 1] + row_ii;
            }
        }
        Some(Self {
            width: dst_w,
            height: dst_h,
            pixels,
            sum_i,
            sum_ii,
        })
    }

    #[inline]
    fn rect_sum(table: &[f64], iw: usize, x: usize, y: usize, w: usize, h: usize) -> f64 {
        table[(y + h) * iw + (x + w)] - table[y * iw + (x + w)] - table[(y + h) * iw + x]
            + table[y * iw + x]
    }

    #[inline]
    fn ncc(&self, tpl: &PreparedTemplate, ox: u32, oy: u32) -> f32 {
        if tpl.data.is_empty() {
            return -1.0;
        }
        let (x, y, tw, th) = (
            ox as usize,
            oy as usize,
            tpl.width as usize,
            tpl.height as usize,
        );
        let iw = self.width as usize + 1;
        let si = Self::rect_sum(&self.sum_i, iw, x, y, tw, th);
        let sii = Self::rect_sum(&self.sum_ii, iw, x, y, tw, th);
        let var_i = sii - si * si / tpl.n;
        if var_i <= 0.0 {
            return -1.0;
        }
        let row_floats = tw * 3;
        let area_stride = self.width as usize * 3;
        // 8-wide unrolled accumulators allow LLVM to emit packed SIMD FMA instructions.
        let mut acc = [0.0f32; 8];
        let mut tail = 0.0f32;
        for dy in 0..th {
            let t_row = &tpl.data[dy * row_floats..(dy + 1) * row_floats];
            let a_start = (y + dy) * area_stride + x * 3;
            let a_row = &self.pixels[a_start..a_start + row_floats];
            let (t_chunks, t_rem) = t_row.as_chunks::<8>();
            let (a_chunks, a_rem) = a_row.as_chunks::<8>();
            for (tc, ac) in t_chunks.iter().zip(a_chunks) {
                for k in 0..8 {
                    acc[k] += tc[k] * ac[k];
                }
            }
            for (&a, &b) in t_rem.iter().zip(a_rem) {
                tail += a * b;
            }
        }
        let dot = acc.iter().sum::<f32>() + tail;
        (f64::from(dot) / var_i.sqrt()) as f32
    }
}

/// Iterates `0..=max` outward from `max / 2` so centered templates hit on the first check.
fn center_offsets(max: u32) -> impl Iterator<Item = u32> {
    let mid = max / 2;
    std::iter::once(mid).chain((1..=max).flat_map(move |d| {
        let left = mid.checked_sub(d);
        let right = (mid + d <= max).then_some(mid + d);
        left.into_iter().chain(right)
    }))
}

/// Whether the frame's sort buttons match a precomputed `PreparedSort`, with center-first early exit.
pub fn sorted_by_default_prepared(image: &RgbImage, card_height: u32, sort: &PreparedSort) -> bool {
    for size in SIZES {
        let unit = (card_height as f32 * size).round() as u32;
        let Some(stats) = AreaStats::from_region(image, unit, SORT_BUTTONS, SLACK, HEIGHT) else {
            continue;
        };
        if stats.width < sort.total_width || stats.height < sort.height {
            continue;
        }
        for oy in center_offsets(stats.height - sort.height) {
            for ox in center_offsets(stats.width - sort.total_width) {
                let name = stats.ncc(&sort.name, ox, oy);
                if name < MATCH {
                    continue;
                }
                let direction = stats.ncc(&sort.direction, ox + sort.split, oy);
                if direction >= MATCH {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether the frame's sort buttons show the default order, ascending. The
/// order's name and the direction button must both match: the name alone
/// would pass a descending list. Window sizes and game versions shift the
/// buttons a little, so a few sizes and positions are tried.
pub fn sorted_by_default(image: &RgbImage, card_height: u32, template: &RgbImage) -> bool {
    sorted_by_default_prepared(image, card_height, &PreparedSort::new(template))
}

/// Best NCC score of each precomputed title template against `TITLE`, sharing one crop per scale.
pub fn match_titles(image: &RgbImage, card_height: u32, titles: &[PreparedTemplate]) -> Vec<f32> {
    let mut best = vec![f32::MIN; titles.len()];
    for size in TITLE_SIZES {
        let unit = (card_height as f32 * size).round() as u32;
        let Some(stats) = AreaStats::from_region(image, unit, TITLE, SLACK, TITLE_HEIGHT) else {
            continue;
        };
        for (slot, tpl) in best.iter_mut().zip(titles) {
            if stats.width < tpl.width || stats.height < tpl.height {
                continue;
            }
            for oy in 0..=stats.height - tpl.height {
                for ox in 0..=stats.width - tpl.width {
                    let s = stats.ncc(tpl, ox, oy);
                    if s > *slot {
                        *slot = s;
                    }
                }
            }
        }
    }
    best
}

/// Picks the winning title index from `scores`, if one clearly meets `TITLE_MATCH` and `TITLE_LEAD`.
pub fn pick_title(scores: &[f32]) -> Option<usize> {
    let (best, score) = scores
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    let lead = scores
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != best)
        .all(|(_, s)| score - s >= TITLE_LEAD);
    (score >= TITLE_MATCH && lead).then_some(best)
}

/// Which of precomputed `titles` (pictures of `TITLE`) the screen shows, if one clearly does.
pub fn title_prepared(
    image: &RgbImage,
    card_height: u32,
    titles: &[PreparedTemplate],
) -> Option<usize> {
    pick_title(&match_titles(image, card_height, titles))
}

/// Which of `titles` (pictures of `TITLE`) the screen shows, if one clearly does.
pub fn title(image: &RgbImage, card_height: u32, titles: &[RgbImage]) -> Option<usize> {
    let prepared: Vec<PreparedTemplate> = titles.iter().map(PreparedTemplate::new).collect();
    title_prepared(image, card_height, &prepared)
}

/// Whether `image`'s student tab matches a precomputed `PreparedTemplate`, with early exit.
pub fn student_tab_prepared(image: &RgbImage, template: &PreparedTemplate) -> bool {
    let base_unit = (self::unit(image.width(), image.height()) * STUDENT_UNIT).round() as u32;
    for size in SIZES {
        let unit = (base_unit as f32 * size).round() as u32;
        let Some(stats) = AreaStats::from_region(image, unit, STUDENT_TAB, SLACK, HEIGHT) else {
            continue;
        };
        if stats.width < template.width || stats.height < template.height {
            continue;
        }
        for oy in center_offsets(stats.height - template.height) {
            for ox in center_offsets(stats.width - template.width) {
                if stats.ncc(template, ox, oy) >= MATCH {
                    return true;
                }
            }
        }
    }
    false
}

/// How alike the student screen's "基本情報" tab is to `template` (the tab
/// selected), at the unit `STUDENT_UNIT` gives.
pub fn student_tab(image: &RgbImage, template: &RgbImage) -> bool {
    student_tab_prepared(image, &PreparedTemplate::new(template))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::RgbImage;

    use super::{
        Turn, drawn_width, normalize, safe_area, sorted_by_default, too_small, trim, turn,
        width_read_at,
    };
    use crate::grid::find_panel;

    fn root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    fn template() -> RgbImage {
        image::open(root().join("data/sort-default.png"))
            .unwrap()
            .to_rgb8()
    }

    fn shows_default(image: &RgbImage) -> bool {
        find_panel(image).is_some_and(|p| sorted_by_default(image, p.card_height, &template()))
    }

    fn fixture(name: &str) -> RgbImage {
        image::open(root().join("tests/fixtures").join(name))
            .unwrap()
            .to_rgb8()
    }

    #[test]
    fn every_item_list_fixture_is_in_the_default_order() {
        for name in [
            "items-16x9-secretstone.png",
            "items-16x9-list-top.png",
            "items-16x9-coins-materials.png",
            "items-16x9-gifts-tickets.png",
            "items-16x9-event-items.png",
            "items-4x3-ooparts.png",
        ] {
            assert!(shows_default(&fixture(name)), "{name}");
        }
    }

    #[test]
    fn other_screens_are_not_the_item_list() {
        for name in [
            "other/home.png",
            "other/momotalk.png",
            "other/event-stages.png",
        ] {
            assert!(!shows_default(&fixture(name)), "{name}");
        }
    }

    /// The game sizes its parts by the screen's width, whatever its shape
    /// (measured on 2026-10-14: a card is 165 pixels high in a 2222x1250
    /// window, 155 on a phone's 2080-wide safe area, 226 on a 3040x1904 tablet).
    #[test]
    fn the_unit_follows_the_width() {
        for (width, height, unit) in [
            (2222, 1250, 1250.0),
            (2080, 1080, 1170.0),
            (3040, 1904, 1710.0),
        ] {
            assert!(
                (super::unit(width, height) - unit).abs() < 0.01,
                "{width}x{height}"
            );
        }
    }

    /// Each screen is read at the widest of the widths read that it draws the
    /// game's parts no narrower than (a 16:9 window's), scaled down to it.
    #[test]
    fn a_screen_is_read_scaled_down_to_a_width_read_at() {
        assert_eq!(width_read_at(2222.0), 1920);
        assert_eq!(width_read_at(3040.0), 1920);
        assert_eq!(width_read_at(2100.0), 1920);
        assert_eq!(width_read_at(1920.0), 1920);
        assert_eq!(width_read_at(1700.0), 1600);
        assert_eq!(width_read_at(1550.0), 1500);
        assert_eq!(width_read_at(1400.0), 1500);
        assert!((drawn_width(&RgbImage::new(1600, 900)) - 1600.0).abs() < 1.0);
        // A 4:3 window draws its parts as large as a 16:9 window as wide.
        assert!((drawn_width(&RgbImage::new(1744, 1308)) - 1744.0).abs() < 1.0);
        // A window between the widths read is scaled down; one at a width read
        // is read as it is.
        assert_eq!(
            normalize(&RgbImage::new(1700, 956)).dimensions(),
            (1600, 900)
        );
        assert!(matches!(
            normalize(&RgbImage::new(1600, 900)),
            std::borrow::Cow::Borrowed(_)
        ));
        // Screens between 1280 (PC 4:3 default 1280x960) and 1500 are kept 1:1 without upscaling.
        assert!(matches!(
            normalize(&RgbImage::new(1280, 960)),
            std::borrow::Cow::Borrowed(_)
        ));
        assert!(matches!(
            normalize(&RgbImage::new(1440, 1080)),
            std::borrow::Cow::Borrowed(_)
        ));
        // A phone's safe area is scaled down when wider than 1500, and cropped 1:1 when 1280..1500.
        let phone = fixture("android/top-bar.png");
        let mid_phone =
            image::imageops::resize(&phone, 1600, 713, image::imageops::FilterType::Triangle);
        let (mid_l, mid_r) = safe_area(&mid_phone);
        assert_eq!(
            normalize(&mid_phone).dimensions(),
            (mid_r - mid_l, 713),
            "phone safe area in 1280..1500 crops 1:1 without upscaling"
        );
        let small =
            image::imageops::resize(&phone, 1280, 570, image::imageops::FilterType::Triangle);
        // Smaller than 1280 drawn width, a screen is not read at all; 1280x960 (4:3) and 1280x720
        // are accepted.
        assert!(!too_small(&RgbImage::new(1600, 900)));
        assert!(!too_small(&RgbImage::new(1280, 960)));
        assert!(!too_small(&RgbImage::new(1280, 720)));
        assert!(!too_small(&phone));
        assert!(!too_small(&mid_phone));
        assert!(too_small(&RgbImage::new(1279, 960)));
        assert!(too_small(&RgbImage::new(1024, 768)));
        assert!(too_small(&small));
        // Upright, it is no game (it is drawn sideways only), small or not.
        assert!(!too_small(&RgbImage::new(1202, 1920)));
    }

    /// The frame is scaled as `image`'s own resize scales it (with which the references were
    /// drawn and the reading measured), each value within one level: smoothly from far
    /// (Triangle) and sharply from near (Catmull-Rom), a phone's safe area alone.
    #[test]
    fn a_frame_is_scaled_as_the_references_were() {
        use image::imageops::{FilterType, crop_imm, resize};
        let cases = [
            ("items-16x9-list-top.png", 1.0, FilterType::Triangle),
            (
                "items-16x9-list-top.png",
                1700.0 / 2222.0,
                FilterType::CatmullRom,
            ),
            ("android/top-bar.png", 1.0, FilterType::Triangle),
        ];
        for (name, by, filter) in cases {
            let image = fixture(name);
            let image = resize(
                &image,
                (image.width() as f32 * by).round() as u32,
                (image.height() as f32 * by).round() as u32,
                FilterType::Triangle,
            );
            let (left, right) = safe_area(&image);
            let scaled = normalize(&image);
            let area = crop_imm(&image, left, 0, right - left, image.height());
            let wanted = resize(&*area, scaled.width(), scaled.height(), filter);
            let far = scaled
                .as_raw()
                .iter()
                .zip(wanted.as_raw())
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            assert!(far <= Some(1), "{name} at {by}: off by {far:?}");
        }
    }

    /// A phone keeps the game in from its rounded corners and its camera, as
    /// far on either side: the top bar shows how far (measured on 2026-10-14
    /// on a Pixel 9 at 2424x1080: the student panel's parts lie as at 16:9 in
    /// 2082 columns from 170 or so, the back button and the bar 172). A
    /// window keeps it all.
    #[test]
    fn the_safe_area_is_as_far_in_as_the_top_bar_starts() {
        let (left, right) = safe_area(&fixture("android/top-bar.png"));
        assert!(
            left.abs_diff(171) <= 2 && left + right == 2424,
            "{left}..{right}"
        );
        // Scaled down to the width it is read at.
        let phone = fixture("android/top-bar.png");
        let normal = normalize(&phone);
        let height = 1080.0 * 1920.0 / f64::from(right - left);
        assert_eq!(normal.width(), 1920);
        assert!((f64::from(normal.height()) - height).abs() < 1.0);
        for name in [
            "items-16x9-list-top.png",
            "items-4x3-ooparts.png",
            "credits/credit-02.png",
        ] {
            let image = fixture(name);
            assert_eq!(safe_area(&image), (0, image.width()), "{name}");
        }
    }

    /// A frame sent letterboxed comes back as the game drew it; one mostly
    /// black (a loading screen) stays as it is.
    #[test]
    fn black_borders_are_cut_off() {
        let game = RgbImage::from_fn(640, 300, |x, y| [x as u8 | 64, y as u8 | 64, 128].into());
        let mut boxed = RgbImage::new(700, 500);
        image::imageops::replace(&mut boxed, &game, 30, 100);
        assert_eq!(*trim(&boxed), game);
        assert_eq!(*trim(&game), game);
        // A screen sent upright into a wide stream.
        let upright = RgbImage::from_fn(160, 500, |x, y| [x as u8 | 64, y as u8 | 64, 128].into());
        let mut wide = RgbImage::new(900, 500);
        image::imageops::replace(&mut wide, &upright, 370, 0);
        assert_eq!(*trim(&wide), upright);
        let mut dark = RgbImage::new(400, 300);
        image::imageops::replace(
            &mut dark,
            &RgbImage::from_pixel(100, 100, [255; 3].into()),
            150,
            100,
        );
        assert_eq!(*trim(&dark), dark);
    }

    /// A phone held sideways may send its screen upright: the top bar on one
    /// side tells which way to turn it back.
    #[test]
    fn a_frame_sent_upright_is_turned_back() {
        let phone = fixture("android/top-bar.png");
        let left = image::imageops::rotate270(&phone);
        let right = image::imageops::rotate90(&phone);
        assert_eq!(turn(&left), Some(Turn::Clockwise));
        assert_eq!(turn(&right), Some(Turn::Counterclockwise));
        assert_eq!(Turn::Clockwise.apply(&left), phone);
        assert_eq!(Turn::Counterclockwise.apply(&right), phone);
        assert_eq!(turn(&phone), None);
        assert_eq!(turn(&RgbImage::new(300, 600)), None);
    }

    /// No descending screenshot yet: the "≡↑" button turned upside down stands in.
    #[test]
    fn a_descending_arrow_is_not_the_default_order() {
        let mut image = fixture("items-16x9-secretstone.png");
        let (x0, y0, x1, y1) = (2050, 158, 2170, 238);
        let button = image::imageops::crop_imm(&image, x0, y0, x1 - x0, y1 - y0).to_image();
        let flipped = image::imageops::flip_vertical(&button);
        image::imageops::replace(&mut image, &flipped, i64::from(x0), i64::from(y0));
        assert!(!shows_default(&image));
    }
}
