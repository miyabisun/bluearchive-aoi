//! Continuous-grayscale, segmentation-free OCR for shop offer bars (`"あとN回購入可能"`) and
//! comma-grouped UI numbers (shop card prices, held shop coins, and top-bar credits).
//!
//! Instead of hard binarization and 8-connected blob segmentation—which lose 1-pixel anti-aliased
//! loops on `'6'`, `'8'`, `'9'`, and `'0'` at smaller resolutions such as PC 4:3 (`1280x960`) or
//! merge touching strokes—each region is resampled directly from the frame into a local-container
//! calibrated continuous `[0.0, 1.0]` grayscale strip and matched against multi-prototype
//! templates (`data/strip.png` and `data/strip.json`, built exclusively from `"role": "tune"`
//! fixtures) using Zero-Mean Normalized Cross-Correlation (ZNCC) and whole-window generative
//! reconstruction checks.

use image::{GrayImage, RgbImage};
use serde::{Deserialize, Serialize};

use crate::shop::Bar;

/// Canonical resampled dimensions of a shop card's `"あとN回購入可能"` navy bar.
pub const BAR_STRIP_W: usize = 192;
pub const BAR_STRIP_H: usize = 18;
/// Canonical glyph patch height inside `BAR_STRIP_H`.
pub const BAR_GLYPH_H: usize = 14;
/// Canonical patch widths for `"あと"`, a tabular bar digit (`0..=9`), and `"回購入"`.
pub const BAR_ATO_W: usize = 34;
pub const BAR_DIGIT_W: usize = 11;
pub const BAR_KAI_W: usize = 50;
/// Tabular horizontal advance of one digit (`0..=9`, including `'1'`) in `BAR_STRIP_W` units.
pub const BAR_DIGIT_ADV: f32 = 10.45;
/// Horizontal offset from the left edge of the `"あと"` patch to the first digit's tabular slot.
pub const BAR_ATO_TO_DIGIT: f32 = 33.8;
/// Horizontal offset from the left edge of the `"回購入"` patch to the end of the last digit slot.
pub const BAR_KAI_FROM_DIGIT_END: f32 = -0.2;

/// Canonical cap height (in resampled strip pixels) for UI numbers (`price`, `held`, `credit`).
pub const NUM_CAP_H: f32 = 16.0;
/// Canonical patch dimensions for a tabular UI digit (`0..=9`) and a thousands comma (`,`).
pub const NUM_DIGIT_W: usize = 12;
pub const NUM_DIGIT_H: usize = 16;
pub const NUM_COMMA_W: usize = 6;
pub const NUM_COMMA_H: usize = 19;
/// Nominal tabular horizontal advance of one UI digit at `NUM_CAP_H = 16.0`, and comma ratio.
pub const NUM_DIGIT_ADV: f32 = 11.41;
pub const NUM_COMMA_RATIO: f32 = 0.485;

/// Computes `(rect, cap_h)` inside the pure dark-navy price pill below `bar`, strictly within both
/// the pill's cyan rim and `shop::price_shapes`'s unmasked fixture area.
pub fn shop_price_roi(u: f32, bar: &Bar) -> Option<((f32, f32, f32, f32), f32)> {
    if bar.right <= bar.left {
        return None;
    }
    let bw = (bar.right - bar.left) as f32;
    let x0 = bar.left as f32 + 0.085 * u;
    let x1 = bar.right as f32 - 0.045 * u;
    let y0 = (bar.bottom as f32 + 0.086 * bw).max(bar.bottom as f32 + 0.012 * u);
    let y1 = (bar.bottom as f32 + 0.236 * bw).min(bar.bottom as f32 + 0.048 * u);
    (x0 < x1 && y0 < y1).then_some(((x0, y0, x1, y1), 0.105 * bw))
}

/// Computes `(rect, cap_h)` for a shop's top-right held coin count whose icon center lies `at`
/// units from the right edge of `image`.
pub fn shop_held_roi(width: u32, u: f32, at: f32) -> Option<((f32, f32, f32, f32), f32)> {
    let w = width as f32;
    let cx = w - at * u;
    let (x0, x1) = (cx + 0.03 * u, cx + 0.20 * u);
    let (y0, y1) = (0.095 * u, 0.145 * u);
    (x0 >= 0.0 && x1 <= w && x0 < x1 && y0 < y1).then_some(((x0, y0, x1, y1), 0.0248 * u))
}

/// Computes `(rect, cap_h)` for the top-bar credits inside `credit::NUMBER`.
pub fn credit_roi(width: u32, height: u32, u: f32) -> Option<((f32, f32, f32, f32), f32)> {
    let (w, h) = (width as f32, height as f32);
    let (x0, x1) = (w - 0.779 * u, w - 0.556 * u);
    let (y0, y1) = (0.012 * u, 0.050 * u);
    (x0 >= 0.0 && y0 >= 0.0 && x1 <= w && y1 <= h && x0 < x1 && y0 < y1)
        .then_some(((x0, y0, x1, y1), 0.0226 * u))
}

/// Minimum raw contrast (`fg - bg` in `[0, 255]`) required before normalizing a strip.
const BAR_MIN_CONTRAST: f32 = 32.0;
const NUM_MIN_CONTRAST: f32 = 38.0;
/// Minimum bright-background 75th-percentile luminance for dark-on-bright numbers (`held`/`credit`).
const BRIGHT_BG_MIN: f32 = 180.0;
/// Maximum dark-background 25th-percentile signal for white-on-navy price pills.
const DARK_BG_MAX: f32 = 105.0;

/// Minimum ZNCC thresholds and runner-up margins enforcing "exact match or reject (`None`)".
const BAR_ANCHOR_MIN: f32 = 0.68;
const BAR_SLOT_MIN: f32 = 0.74;
const BAR_MARGIN_MIN: f32 = 0.040;
const BAR_WHOLE_MIN: f32 = 0.76;
const BAR_TIE_MARGIN: f32 = 0.035;

const NUM_SLOT_MIN: f32 = 0.74;
const NUM_MARGIN_MIN: f32 = 0.040;
const NUM_COMMA_MIN: f32 = 0.38;
const NUM_WHOLE_MIN: f32 = 0.78;
const NUM_TIE_MARGIN: f32 = 0.035;

/// Minimum sum of squared deviations on a candidate image window to evaluate ZNCC.
const MIN_PATCH_ENERGY: f32 = 0.25;

/// Foreground/background polarity when extracting a grayscale strip from an RGB image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrayMode {
    /// White/light letters on a dark navy shop bar (BT.601 luminance).
    BarLum,
    /// White digits on a dark navy price pill bordered by cyan (red-weighted to suppress cyan).
    WhiteOnNavyPrice,
    /// Dark navy digits on a bright white pill or top bar (inverted BT.601 luminance).
    DarkOnBright,
}

/// Number reading configuration for `StripBank::read_formatted_number`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberKind {
    /// Centered price on a shop card (`1..=999,999`).
    ShopPrice,
    /// Left-aligned held coin count at the top of a shop (`0..=99,999,999`).
    ShopHeld,
    /// Left-aligned credit count on the top resource bar (`0..=9,999,999,999`).
    Credits,
}

/// One continuous-grayscale template prototype with precomputed zero-mean, unit-L2-norm weights.
#[derive(Debug, Clone)]
pub struct Patch {
    pub width: usize,
    pub height: usize,
    /// Raw `[0.0, 1.0]` contrast-normalized pixel intensities (`width * height`).
    pub raw: Vec<f32>,
    /// Zero-mean, unit-L2-norm weights (`width * height`) for single-dot-product ZNCC.
    pub norm: Vec<f32>,
}

impl Patch {
    /// Builds a `Patch` from `[0.0, 1.0]` row-major pixel values of `width * height`.
    pub fn from_raw(width: usize, height: usize, raw: Vec<f32>) -> Self {
        assert_eq!(
            raw.len(),
            width * height,
            "patch raw length must match width * height"
        );
        let n = raw.len().max(1) as f32;
        let mean = raw.iter().sum::<f32>() / n;
        let mut norm = Vec::with_capacity(raw.len());
        let mut energy = 0.0f32;
        for &v in &raw {
            let d = v - mean;
            norm.push(d);
            energy += d * d;
        }
        if energy > 1e-6 {
            let inv = 1.0 / energy.sqrt();
            for d in &mut norm {
                *d *= inv;
            }
        } else {
            norm.fill(0.0);
        }
        Self {
            width,
            height,
            raw,
            norm,
        }
    }

    fn heap_bytes(&self) -> usize {
        (self.raw.capacity() + self.norm.capacity()) * size_of::<f32>()
    }
}

/// Serializable index entry pointing to a rectangle inside the `data/strip.png` grayscale atlas.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AtlasRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// JSON metadata accompanying `data/strip.png`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StripIndex {
    pub ato: Vec<AtlasRect>,
    pub kai: Vec<AtlasRect>,
    pub bar_digits: [Vec<AtlasRect>; 10],
    pub num_digits: [Vec<AtlasRect>; 10],
    pub num_commas: Vec<AtlasRect>,
}

/// Pre-normalized continuous-grayscale template bank for shop bars and formatted UI numbers.
#[derive(Debug, Clone)]
pub struct StripBank {
    pub ato: Vec<Patch>,
    pub kai: Vec<Patch>,
    pub bar_digits: [Vec<Patch>; 10],
    pub num_digits: [Vec<Patch>; 10],
    pub num_commas: Vec<Patch>,
}

impl StripBank {
    /// Decodes a `StripBank` from `data/strip.png` bytes and `data/strip.json` text.
    pub fn decode(png_bytes: &[u8], json_str: &str) -> Result<Self, String> {
        let index: StripIndex =
            serde_json::from_str(json_str).map_err(|e| format!("strip.json: {e}"))?;
        let atlas = image::load_from_memory(png_bytes)
            .map_err(|e| format!("strip.png: {e}"))?
            .to_luma8();
        let cut = |r: AtlasRect, (exp_w, exp_h): (usize, usize)| -> Result<Patch, String> {
            let (w, h) = (r.w as usize, r.h as usize);
            if (w, h) != (exp_w, exp_h) {
                return Err(format!(
                    "atlas rect ({}, {}, {}, {}) expected size {exp_w}x{exp_h}",
                    r.x, r.y, r.w, r.h
                ));
            }
            let end_x =
                r.x.checked_add(r.w)
                    .filter(|&x| x <= atlas.width())
                    .ok_or_else(|| {
                        format!(
                            "atlas rect ({}, {}, {}, {}) out of bounds {}x{}",
                            r.x,
                            r.y,
                            r.w,
                            r.h,
                            atlas.width(),
                            atlas.height()
                        )
                    })?;
            let end_y =
                r.y.checked_add(r.h)
                    .filter(|&y| y <= atlas.height())
                    .ok_or_else(|| {
                        format!(
                            "atlas rect ({}, {}, {}, {}) out of bounds {}x{}",
                            r.x,
                            r.y,
                            r.w,
                            r.h,
                            atlas.width(),
                            atlas.height()
                        )
                    })?;
            let mut raw = Vec::with_capacity(w * h);
            for y in r.y..end_y {
                for x in r.x..end_x {
                    raw.push(f32::from(atlas.get_pixel(x, y).0[0]) / 255.0);
                }
            }
            Ok(Patch::from_raw(w, h, raw))
        };
        let cut_vec = |rects: &[AtlasRect], exp: (usize, usize)| -> Result<Vec<Patch>, String> {
            rects.iter().copied().map(|r| cut(r, exp)).collect()
        };
        let mut bar_digits: [Vec<Patch>; 10] = std::array::from_fn(|_| Vec::new());
        for (d, rects) in index.bar_digits.iter().enumerate() {
            bar_digits[d] = cut_vec(rects, (BAR_DIGIT_W, BAR_GLYPH_H))?;
        }
        let mut num_digits: [Vec<Patch>; 10] = std::array::from_fn(|_| Vec::new());
        for (d, rects) in index.num_digits.iter().enumerate() {
            num_digits[d] = cut_vec(rects, (NUM_DIGIT_W, NUM_DIGIT_H))?;
        }
        Ok(Self {
            ato: cut_vec(&index.ato, (BAR_ATO_W, BAR_GLYPH_H))?,
            kai: cut_vec(&index.kai, (BAR_KAI_W, BAR_GLYPH_H))?,
            bar_digits,
            num_digits,
            num_commas: cut_vec(&index.num_commas, (NUM_COMMA_W, NUM_COMMA_H))?,
        })
    }

    /// Packs this `StripBank` into a compact 8-bit grayscale atlas (`GrayImage`) and `StripIndex`.
    pub fn encode(&self) -> (GrayImage, StripIndex) {
        const COLS: u32 = 256;
        let mut all: Vec<&Patch> = Vec::new();
        all.extend(&self.ato);
        all.extend(&self.kai);
        for ds in &self.bar_digits {
            all.extend(ds);
        }
        for ds in &self.num_digits {
            all.extend(ds);
        }
        all.extend(&self.num_commas);

        let (mut cx, mut cy, mut row_h) = (0u32, 0u32, 0u32);
        let mut placed = Vec::with_capacity(all.len());
        for p in &all {
            let (pw, ph) = (p.width as u32, p.height as u32);
            if cx + pw > COLS {
                cx = 0;
                cy += row_h + 1;
                row_h = 0;
            }
            placed.push(AtlasRect {
                x: cx,
                y: cy,
                w: pw,
                h: ph,
            });
            cx += pw + 1;
            row_h = row_h.max(ph);
        }
        let total_h = (cy + row_h).max(1);
        let mut atlas = GrayImage::new(COLS, total_h);
        for (p, r) in all.iter().zip(&placed) {
            for dy in 0..r.h {
                for dx in 0..r.w {
                    let v = (p.raw[dy as usize * p.width + dx as usize].clamp(0.0, 1.0) * 255.0)
                        .round() as u8;
                    atlas.put_pixel(r.x + dx, r.y + dy, image::Luma([v]));
                }
            }
        }

        let mut it = placed.into_iter();
        let mut take_n = |n: usize| -> Vec<AtlasRect> { it.by_ref().take(n).collect() };
        let ato = take_n(self.ato.len());
        let kai = take_n(self.kai.len());
        let bar_digits = std::array::from_fn(|d| take_n(self.bar_digits[d].len()));
        let num_digits = std::array::from_fn(|d| take_n(self.num_digits[d].len()));
        let num_commas = take_n(self.num_commas.len());
        (
            atlas,
            StripIndex {
                ato,
                kai,
                bar_digits,
                num_digits,
                num_commas,
            },
        )
    }

    /// Approximate heap memory used by all pre-normalized patches, in bytes.
    pub fn heap_bytes(&self) -> usize {
        let vec_bytes = |v: &Vec<Patch>| {
            v.capacity() * size_of::<Patch>() + v.iter().map(Patch::heap_bytes).sum::<usize>()
        };
        vec_bytes(&self.ato)
            + vec_bytes(&self.kai)
            + self.bar_digits.iter().map(&vec_bytes).sum::<usize>()
            + self.num_digits.iter().map(&vec_bytes).sum::<usize>()
            + vec_bytes(&self.num_commas)
    }

    /// Reads `"あとN回購入可能"` from `bar` in `image` using local bar-width self-calibration,
    /// `"あと"`..`"回購入"` ZNCC anchoring, tabular slot ZNCC + margin checks, and whole-window
    /// generative reconstruction verification.
    pub fn read_shop_bar(&self, image: &RgbImage, bar: &Bar) -> Option<u32> {
        if bar.right <= bar.left || bar.bottom < bar.top {
            return None;
        }
        let rect = (
            bar.left as f32,
            bar.top as f32,
            bar.right as f32,
            (bar.bottom + 1) as f32,
        );
        let strip = resample_and_normalize(
            image,
            rect,
            (BAR_STRIP_W, BAR_STRIP_H),
            GrayMode::BarLum,
            BAR_MIN_CONTRAST,
        )?;

        let best_ato = search_anchor(&strip, 14..=42, 0..=(BAR_STRIP_H - BAR_GLYPH_H), &self.ato)?;
        let y_min = best_ato.1.saturating_sub(1);
        let y_max = (best_ato.1 + 1).min(BAR_STRIP_H - BAR_GLYPH_H);
        let best_kai = search_anchor(&strip, 70..=106, y_min..=y_max, &self.kai)?;

        let text_mid = 0.5 * (best_ato.0 as f32 + (best_kai.0 as f32 + 85.0));
        if (text_mid - (BAR_STRIP_W as f32 * 0.5)).abs() > 7.5 {
            return None;
        }

        let d_left_nom = best_ato.0 as f32 + BAR_ATO_TO_DIGIT;
        let span = (best_kai.0 as f32 + BAR_KAI_FROM_DIGIT_END) - d_left_nom;
        let k = (1usize..=3).find(|&k| (span - k as f32 * BAR_DIGIT_ADV).abs() <= 2.7)?;
        let step = (span / k as f32).clamp(9.7, 11.2);

        let mut best_primary: Option<(f32, u32)> = None;
        let mut best_alt: Option<(f32, u32)> = None;
        for dy in y_min..=y_max {
            for dx_half in -3i32..=3 {
                let base_x = d_left_nom + dx_half as f32 * 0.5;
                if base_x >= 1.0
                    && let Some(cand) = self.eval_bar_hypothesis(&strip, (k, base_x, step), dy)
                {
                    record_candidate(&mut best_primary, &mut best_alt, cand);
                }
            }
        }
        let (win_score, win_val) = best_primary?;
        if let Some((alt_score, _)) = best_alt
            && win_score - alt_score < BAR_TIE_MARGIN
        {
            return None;
        }
        Some(win_val)
    }

    fn eval_bar_hypothesis(
        &self,
        strip: &[f32],
        (k, base_x, step): (usize, f32, f32),
        dy: usize,
    ) -> Option<(f32, u32)> {
        let mut val = 0u32;
        let mut slot_sum = 0.0f32;
        let mut chosen: Vec<(usize, &Patch)> = Vec::with_capacity(k);
        for j in 0..k {
            let nom_x = (base_x + j as f32 * step).round() as i32;
            let (d, score, win_patch) = match_digit_slot(
                (&self.bar_digits, BAR_DIGIT_W),
                (strip, BAR_STRIP_W),
                (nom_x, dy),
                k > 1 && j == 0,
                (BAR_SLOT_MIN, BAR_MARGIN_MIN),
            )?;
            val = val * 10 + d as u32;
            slot_sum += score;
            chosen.push(win_patch);
        }
        let nom_end = ((base_x + k as f32 * step).ceil() as usize).min(BAR_STRIP_W);
        let whole = whole_window_zncc(
            (strip, BAR_STRIP_W),
            (base_x.floor() as usize, nom_end, dy, BAR_GLYPH_H),
            &chosen,
            &[],
        )?;
        (whole >= BAR_WHOLE_MIN).then_some((whole + 0.5 * (slot_sum / k as f32), val))
    }

    /// Reads a comma-formatted non-negative integer (`d{1,3}(,d{3})*`) from `rect = (x0, y0, x1, y1)`
    /// in `image`, given its nominal digit cap height `cap_h` in source pixels.
    pub fn read_formatted_number(
        &self,
        image: &RgbImage,
        rect: (f32, f32, f32, f32),
        cap_h: f32,
        kind: NumberKind,
    ) -> Option<u64> {
        let (strip, dst_w, dst_h) = prepare_number_strip(image, rect, cap_h, kind)?;
        let (c_left, c_right, y_est) = locate_number_cluster(&strip, (dst_w, dst_h), kind)?;
        let max_y0 = dst_h.saturating_sub(NUM_DIGIT_H);
        let max_digits = match kind {
            NumberKind::ShopPrice => 6,
            NumberKind::ShopHeld => 8,
            NumberKind::Credits => 10,
        };
        let cluster_w = (c_right - c_left) as f32;
        let mut best_primary: Option<(f32, u64)> = None;
        let mut best_alt: Option<(f32, u64)> = None;

        for k in 1..=max_digits {
            let total_units = k as f32 + NUM_COMMA_RATIO * ((k - 1) / 3) as f32;
            let nom_w = total_units * NUM_DIGIT_ADV;
            if cluster_w < nom_w * 0.90 - 5.2 || cluster_w > nom_w * 1.10 + 1.8 {
                continue;
            }
            let scales: &[f32] = if k <= 2 {
                &[0.97, 1.00, 1.03]
            } else {
                &[0.95, 0.98, 1.00, 1.02, 1.05]
            };
            for &sc in scales {
                let adv = NUM_DIGIT_ADV * sc;
                let c_adv = adv * NUM_COMMA_RATIO;
                let span_w = total_units * adv;
                for x_off_half in -7i32..=2 {
                    let start_x = c_left as f32 + x_off_half as f32 * 0.5;
                    let end_x = start_x + span_w;
                    if start_x < -0.5
                        || end_x < c_right as f32 - 1.2
                        || end_x > c_right as f32 + 4.5
                        || end_x > dst_w as f32 + 0.5
                    {
                        continue;
                    }
                    for dy in y_est.saturating_sub(2)..=(y_est + 2).min(max_y0) {
                        if let Some(cand) = self.eval_formatted_hypothesis(
                            &strip,
                            (dst_w, dst_h),
                            (k, adv, c_adv),
                            (start_x, dy),
                        ) {
                            record_candidate(&mut best_primary, &mut best_alt, cand);
                        }
                    }
                }
            }
        }

        let (win_score, win_val) = best_primary?;
        if let Some((alt_score, _)) = best_alt
            && win_score - alt_score < NUM_TIE_MARGIN
        {
            return None;
        }
        Some(win_val)
    }

    /// Scores one `(k, adv, c_adv, start_x, dy)` hypothesis across all `k` digits and `(k-1)/3`
    /// commas, returning `(combined_score, parsed_value)` if every slot and whole-strip generative
    /// check passes.
    fn eval_formatted_hypothesis(
        &self,
        strip: &[f32],
        (dst_w, dst_h): (usize, usize),
        (k, adv, c_adv): (usize, f32, f32),
        (start_x, dy): (f32, usize),
    ) -> Option<(f32, u64)> {
        let mut cur_x = start_x;
        let mut val = 0u64;
        let mut slot_sum = 0.0f32;
        let mut placed_digits: Vec<(usize, &Patch)> = Vec::with_capacity(k);
        let mut placed_commas: Vec<(usize, &Patch)> = Vec::new();

        for j in 0..k {
            let (d, score, win_patch) = match_digit_slot(
                (&self.num_digits, NUM_DIGIT_W),
                (strip, dst_w),
                (cur_x.round() as i32, dy),
                k > 1 && j == 0,
                (NUM_SLOT_MIN, NUM_MARGIN_MIN),
            )?;
            val = val.checked_mul(10)?.checked_add(d as u64)?;
            slot_sum += score;
            placed_digits.push(win_patch);
            cur_x += adv;

            let rem = k - 1 - j;
            if rem > 0 && rem.is_multiple_of(3) {
                let (cx, cp) =
                    self.match_comma_slot(strip, (dst_w, dst_h), (cur_x.round() as i32, dy))?;
                placed_commas.push((cx, cp));
                cur_x += c_adv;
            }
        }

        let gen_h = if placed_commas.is_empty() {
            NUM_DIGIT_H
        } else {
            NUM_COMMA_H.min(dst_h.saturating_sub(dy))
        };
        let nom_end = (cur_x.ceil() as usize).min(dst_w);
        let whole = whole_window_zncc(
            (strip, dst_w),
            (start_x.max(0.0).floor() as usize, nom_end, dy, gen_h),
            &placed_digits,
            &placed_commas,
        )?;
        (whole >= NUM_WHOLE_MIN).then_some((whole + 0.5 * (slot_sum / k as f32), val))
    }

    fn match_comma_slot<'a>(
        &'a self,
        strip: &[f32],
        (dst_w, dst_h): (usize, usize),
        (c_nom_x, dy): (i32, usize),
    ) -> Option<(usize, &'a Patch)> {
        let comma_h = NUM_COMMA_H.min(dst_h.saturating_sub(dy));
        if comma_h < NUM_DIGIT_H + 1 {
            return None;
        }
        let mut best_c: Option<(f32, usize, &Patch)> = None;
        for nudge in [-1i32, 0, 1] {
            let cx = c_nom_x + nudge;
            if cx < 0 || (cx as usize) + NUM_COMMA_W > dst_w {
                continue;
            }
            let cx = cx as usize;
            let mut upper_sum = 0.0f32;
            for uy in (dy + 1)..(dy + 9).min(dst_h) {
                for ux in (cx + 1)..(cx + NUM_COMMA_W - 1) {
                    upper_sum += strip[uy * dst_w + ux];
                }
            }
            if upper_sum / (8.0 * (NUM_COMMA_W - 2) as f32) > 0.34 {
                continue;
            }
            for cp in &self.num_commas {
                let s = zncc_cropped_h(strip, dst_w, cx, dy, cp, comma_h);
                if best_c.is_none_or(|(bs, _, _)| s > bs) {
                    best_c = Some((s, cx, cp));
                }
            }
        }
        let (c_score, cx, cp) = best_c?;
        (c_score >= NUM_COMMA_MIN).then_some((cx, cp))
    }
}

fn search_anchor(
    strip: &[f32],
    xs: std::ops::RangeInclusive<usize>,
    ys: std::ops::RangeInclusive<usize>,
    protos: &[Patch],
) -> Option<(usize, usize, f32)> {
    let mut best = (0usize, 0usize, f32::NEG_INFINITY);
    for y in ys {
        for x in xs.clone() {
            let s = best_patch_zncc(strip, BAR_STRIP_W, x, y, protos);
            if s > best.2 {
                best = (x, y, s);
            }
        }
    }
    (best.2 >= BAR_ANCHOR_MIN).then_some(best)
}

fn match_digit_slot<'a>(
    (bank, digit_w): (&'a [Vec<Patch>; 10], usize),
    (strip, strip_w): (&[f32], usize),
    (nom_x, dy): (i32, usize),
    forbid_zero: bool,
    (slot_min, margin_min): (f32, f32),
) -> Option<(usize, f32, (usize, &'a Patch))> {
    let mut digit_scores = [(f32::NEG_INFINITY, None::<(usize, &Patch)>); 10];
    for (d, protos) in bank.iter().enumerate() {
        if forbid_zero && d == 0 {
            continue;
        }
        for nudge in [-1i32, 0, 1] {
            let sx = nom_x + nudge;
            if sx < 0 || (sx as usize) + digit_w > strip_w {
                continue;
            }
            let sx = sx as usize;
            for p in protos {
                let s = zncc_at(strip, strip_w, sx, dy, p) - if nudge == 0 { 0.0 } else { 0.012 };
                if s > digit_scores[d].0 {
                    digit_scores[d] = (s, Some((sx, p)));
                }
            }
        }
    }
    let (mut b_d, mut b_s, mut s_s) = (0usize, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (d, &(s, _)) in digit_scores.iter().enumerate() {
        if s > b_s {
            s_s = b_s;
            b_s = s;
            b_d = d;
        } else if s > s_s {
            s_s = s;
        }
    }
    let win_patch = digit_scores[b_d].1?;
    (b_s >= slot_min && (b_s - s_s) >= margin_min).then_some((b_d, b_s, win_patch))
}

fn whole_window_zncc(
    (strip, strip_w): (&[f32], usize),
    (nom_start, nom_end, dy, gen_h): (usize, usize, usize, usize),
    digits: &[(usize, &Patch)],
    commas: &[(usize, &Patch)],
) -> Option<f32> {
    let first = digits.first()?;
    let w_x0 = nom_start.min(first.0);
    let last_end = digits.last().map_or(w_x0, |(sx, p)| sx + p.width);
    let w_x1 = last_end.max(nom_end).min(strip_w);
    if w_x1 <= w_x0 {
        return None;
    }
    let win_w = w_x1 - w_x0;
    let mut synth = vec![0.0f32; win_w * gen_h];
    for &(sx, p) in digits.iter().chain(commas.iter()) {
        for py in 0..p.height.min(gen_h) {
            for px in 0..p.width {
                if sx + px >= w_x0 && sx + px < w_x1 {
                    let ox = sx + px - w_x0;
                    let dst = &mut synth[py * win_w + ox];
                    *dst = dst.max(p.raw[py * p.width + px]);
                }
            }
        }
    }
    let synth_patch = Patch::from_raw(win_w, gen_h, synth);
    Some(zncc_at(strip, strip_w, w_x0, dy, &synth_patch))
}

/// Resamples, contrast-normalizes, and pads `rect` into a canonical `NUM_CAP_H = 16.0` grayscale
/// strip `(strip, dst_w, dst_h)` shared between `StripBank::read_formatted_number` and
/// `examples/build_strip.rs`.
pub fn prepare_number_strip(
    image: &RgbImage,
    rect: (f32, f32, f32, f32),
    cap_h: f32,
    kind: NumberKind,
) -> Option<(Vec<f32>, usize, usize)> {
    let (x0, y0, x1, y1) = rect;
    if cap_h <= 2.0
        || x1 <= x0
        || y1 <= y0
        || x0 < 0.0
        || y0 < 0.0
        || x1 > image.width() as f32
        || y1 > image.height() as f32
    {
        return None;
    }
    let scale = NUM_CAP_H / cap_h;
    let raw_w = ((x1 - x0) * scale).round() as usize;
    let dst_h = ((y1 - y0) * scale).round() as usize;
    if raw_w < NUM_DIGIT_W || dst_h < NUM_DIGIT_H + 2 {
        return None;
    }
    let mode = match kind {
        NumberKind::ShopPrice => GrayMode::WhiteOnNavyPrice,
        NumberKind::ShopHeld | NumberKind::Credits => GrayMode::DarkOnBright,
    };
    let raw_strip = resample_and_normalize(image, rect, (raw_w, dst_h), mode, NUM_MIN_CONTRAST)?;
    // `shop_price_roi` stays strictly inside `shop::DIGITS` (`0.085*u .. -0.045*u`) where repo
    // fixtures are unmasked (~50 px at `NUM_CAP_H = 16`, just fitting 4-digit `"1,800"`). Restore
    // 2 px of pure dark-navy pill margin (`0.0`) on each end without sampling masked pixels.
    if kind == NumberKind::ShopPrice {
        const PAD: usize = 2;
        let padded_w = raw_w + PAD * 2;
        let mut padded = vec![0.0f32; padded_w * dst_h];
        for y in 0..dst_h {
            padded[y * padded_w + PAD..y * padded_w + PAD + raw_w]
                .copy_from_slice(&raw_strip[y * raw_w..(y + 1) * raw_w]);
        }
        Some((padded, padded_w, dst_h))
    } else {
        Some((raw_strip, raw_w, dst_h))
    }
}

fn locate_number_cluster(
    strip: &[f32],
    (dst_w, dst_h): (usize, usize),
    kind: NumberKind,
) -> Option<(usize, usize, usize)> {
    let y_in0 = 2usize.min(dst_h - 1);
    let y_in1 = dst_h.saturating_sub(2).max(y_in0 + 1);
    let mut clusters: Vec<(usize, usize)> = Vec::new();
    for x in 0..dst_w {
        let mut m1 = 0.0f32;
        let mut m2 = 0.0f32;
        for y in y_in0..y_in1 {
            let v = strip[y * dst_w + x];
            if v > m1 {
                m2 = m1;
                m1 = v;
            } else if v > m2 {
                m2 = v;
            }
        }
        if m2 >= 0.42 {
            match clusters.last_mut() {
                Some(last) if x <= last.1 + 10 => last.1 = x + 1,
                _ => clusters.push((x, x + 1)),
            }
        }
    }
    clusters.retain(|&(l, r)| r - l >= 3);
    if clusters.len() != 1 {
        return None;
    }
    let (c_left, c_right) = clusters[0];
    if matches!(kind, NumberKind::ShopHeld | NumberKind::Credits) && c_left > 24 {
        return None;
    }
    let min_left_pad = usize::from(kind != NumberKind::Credits);
    if c_left < min_left_pad || c_right + 1 > dst_w {
        return None;
    }

    let mut row_energy = vec![0.0f32; dst_h];
    for (y, e) in row_energy.iter_mut().enumerate() {
        *e = (c_left..c_right)
            .map(|x| strip[y * dst_w + x])
            .filter(|&v| v > 0.35)
            .sum();
    }
    let max_y0 = dst_h.saturating_sub(NUM_DIGIT_H);
    let y_est = (0..=max_y0)
        .max_by(|&a, &b| {
            let sa: f32 = row_energy[a..a + NUM_DIGIT_H].iter().sum();
            let sb: f32 = row_energy[b..b + NUM_DIGIT_H].iter().sum();
            sa.total_cmp(&sb)
        })
        .unwrap_or(0);
    Some((c_left, c_right, y_est))
}

fn record_candidate<T: Copy + Eq>(
    primary: &mut Option<(f32, T)>,
    alt: &mut Option<(f32, T)>,
    (score, value): (f32, T),
) {
    match *primary {
        None => *primary = Some((score, value)),
        Some((p_score, p_val)) if p_val == value => {
            if score > p_score {
                *primary = Some((score, value));
            }
        }
        Some((p_score, p_val)) if score > p_score => {
            *alt = Some((p_score, p_val));
            *primary = Some((score, value));
        }
        Some(_) => {
            if alt.is_none_or(|(a_score, _)| score > a_score) {
                *alt = Some((score, value));
            }
        }
    }
}

/// Evaluates scalar pixel intensity `[0.0, 255.0]` for `mode` (higher = more foreground ink).
#[inline]
fn pixel_signal(rgb: [u8; 3], mode: GrayMode) -> f32 {
    let [r, g, b] = rgb.map(f32::from);
    let lum = 0.299 * r + 0.587 * g + 0.114 * b;
    match mode {
        GrayMode::BarLum => lum,
        GrayMode::WhiteOnNavyPrice => {
            let min_c = r.min(g).min(b);
            0.55 * r + 0.45 * min_c
        }
        GrayMode::DarkOnBright => 255.0 - lum,
    }
}

/// Resamples `(x0..x1, y0..y1)` of `image` into a `(dst_w, dst_h)` continuous grayscale buffer:
/// uses exact fractional box integration along axes being downsampled (`scale >= 1.0`) and smooth
/// bilinear interpolation along axes being upsampled (`scale < 1.0`).
pub fn resample_gray(
    image: &RgbImage,
    (x0, y0, x1, y1): (f32, f32, f32, f32),
    (dst_w, dst_h): (usize, usize),
    mode: GrayMode,
) -> Option<Vec<f32>> {
    if dst_w == 0 || dst_h == 0 || x1 <= x0 || y1 <= y0 {
        return None;
    }
    let (img_w, img_h) = (image.width(), image.height());
    if x0 < 0.0 || y0 < 0.0 || x1 > img_w as f32 || y1 > img_h as f32 {
        return None;
    }
    let step_x = (x1 - x0) / dst_w as f32;
    let step_y = (y1 - y0) / dst_h as f32;
    let raw = image.as_raw();
    let stride = img_w as usize * 3;
    let sample = |ix: u32, iy: u32| -> f32 {
        let idx = iy as usize * stride + ix as usize * 3;
        pixel_signal([raw[idx], raw[idx + 1], raw[idx + 2]], mode)
    };

    // Precompute horizontal tap lists `(pixel_index, normalized_weight)` per destination column.
    let x_taps: Vec<Vec<(u32, f32)>> = (0..dst_w)
        .map(|dx| axis_taps(x0, step_x, dx, img_w))
        .collect();
    let y_taps: Vec<Vec<(u32, f32)>> = (0..dst_h)
        .map(|dy| axis_taps(y0, step_y, dy, img_h))
        .collect();

    let mut out = vec![0.0f32; dst_w * dst_h];
    for (dy, yt) in y_taps.iter().enumerate() {
        let row_off = dy * dst_w;
        for (dx, xt) in x_taps.iter().enumerate() {
            let mut acc = 0.0f32;
            for &(iy, wy) in yt {
                let mut row_acc = 0.0f32;
                for &(ix, wx) in xt {
                    row_acc += sample(ix, iy) * wx;
                }
                acc += row_acc * wy;
            }
            out[row_off + dx] = acc;
        }
    }
    Some(out)
}

/// Computes normalized 1D resampling taps `(src_index, weight)`: exact fractional box overlap when
/// `step >= 1.0` (downsampling) and linear center interpolation when `step < 1.0` (upsampling).
fn axis_taps(origin: f32, step: f32, idx: usize, limit: u32) -> Vec<(u32, f32)> {
    let max_i = limit.saturating_sub(1);
    if step < 1.0 {
        let center = (origin + (idx as f32 + 0.5) * step - 0.5).clamp(0.0, max_i as f32);
        let i0 = (center.floor() as u32).min(max_i);
        let i1 = (i0 + 1).min(max_i);
        let frac = center - i0 as f32;
        if i0 == i1 || frac <= 1e-6 {
            vec![(i0, 1.0)]
        } else {
            vec![(i0, 1.0 - frac), (i1, frac)]
        }
    } else {
        let a = (origin + idx as f32 * step).clamp(0.0, limit as f32);
        let b = (origin + (idx as f32 + 1.0) * step).clamp(a, limit as f32);
        let first = (a.floor() as u32).min(max_i);
        let last = ((b.ceil() as u32).saturating_sub(1)).min(max_i);
        let mut taps = Vec::with_capacity((last - first + 1) as usize);
        let mut w_sum = 0.0f32;
        for i in first..=last {
            let lo = a.max(i as f32);
            let hi = b.min((i + 1) as f32);
            let w = (hi - lo).max(0.0);
            if w > 1e-6 {
                taps.push((i, w));
                w_sum += w;
            }
        }
        if w_sum > 1e-6 {
            for (_, w) in &mut taps {
                *w /= w_sum;
            }
        } else {
            taps.push((first, 1.0));
        }
        taps
    }
}

/// Resamples `rect`, checks background brightness / contrast guards, and maps intensities into
/// `[0.0, 1.0]` continuous grayscale.
pub fn resample_and_normalize(
    image: &RgbImage,
    rect: (f32, f32, f32, f32),
    (dst_w, dst_h): (usize, usize),
    mode: GrayMode,
    min_contrast: f32,
) -> Option<Vec<f32>> {
    let mut buf = resample_gray(image, rect, (dst_w, dst_h), mode)?;
    let mut sorted = buf.clone();
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    let bg = sorted[n / 4];
    let fg = sorted[(n * 97 / 100).min(n - 1)];

    match mode {
        GrayMode::DarkOnBright => {
            // Since signal is `255.0 - lum`, bright white background has low `bg` (`<= 255 - 180 = 75`).
            if 255.0 - bg < BRIGHT_BG_MIN {
                return None;
            }
        }
        GrayMode::WhiteOnNavyPrice => {
            if bg > DARK_BG_MAX {
                return None;
            }
        }
        GrayMode::BarLum => {}
    }

    let span = fg - bg;
    if span < min_contrast {
        return None;
    }
    let inv = 1.0 / span;
    for v in &mut buf {
        *v = ((*v - bg) * inv).clamp(0.0, 1.0);
    }
    Some(buf)
}

/// Computes ZNCC between `strip[y0..y0+patch.height, x0..x0+patch.width]` and pre-normalized `patch`.
#[inline]
pub fn zncc_at(strip: &[f32], strip_w: usize, x0: usize, y0: usize, patch: &Patch) -> f32 {
    let (pw, ph) = (patch.width, patch.height);
    let n = (pw * ph) as f32;
    let mut sum = 0.0f32;
    let mut sum_sq = 0.0f32;
    let mut dot = 0.0f32;
    for py in 0..ph {
        let s_row = &strip[(y0 + py) * strip_w + x0..(y0 + py) * strip_w + x0 + pw];
        let p_row = &patch.norm[py * pw..(py + 1) * pw];
        for (&sv, &pv) in s_row.iter().zip(p_row) {
            sum += sv;
            sum_sq += sv * sv;
            dot += sv * pv;
        }
    }
    // Since `sum(patch.norm) == 0`, `sum_i (sv_i - mean_s) * pv_i == sum_i sv_i * pv_i == dot`!
    let energy = sum_sq - (sum * sum) / n;
    if energy < MIN_PATCH_ENERGY {
        return 0.0;
    }
    dot / energy.sqrt()
}

/// Computes ZNCC using the top `crop_h` rows of `patch` (when a bottom comma approaches the strip floor).
fn zncc_cropped_h(
    strip: &[f32],
    strip_w: usize,
    x0: usize,
    y0: usize,
    patch: &Patch,
    crop_h: usize,
) -> f32 {
    if crop_h >= patch.height {
        return zncc_at(strip, strip_w, x0, y0, patch);
    }
    let pw = patch.width;
    let raw_sub = patch.raw[..pw * crop_h].to_vec();
    let sub = Patch::from_raw(pw, crop_h, raw_sub);
    zncc_at(strip, strip_w, x0, y0, &sub)
}

#[inline]
fn best_patch_zncc(strip: &[f32], strip_w: usize, x0: usize, y0: usize, protos: &[Patch]) -> f32 {
    protos
        .iter()
        .map(|p| zncc_at(strip, strip_w, x0, y0, p))
        .fold(f32::NEG_INFINITY, f32::max)
}

#[cfg(test)]
mod tests {
    use image::Rgb;

    use super::*;

    #[test]
    fn resample_gray_interpolates_smoothly_when_upsampling_and_averages_when_downsampling() {
        // 4x1 ramp `[0, 100, 200, 200]` upsampled to 8x1 must interpolate smoothly without staircases.
        let mut src = RgbImage::new(4, 1);
        src.put_pixel(0, 0, Rgb([0, 0, 0]));
        src.put_pixel(1, 0, Rgb([100, 100, 100]));
        src.put_pixel(2, 0, Rgb([200, 200, 200]));
        src.put_pixel(3, 0, Rgb([200, 200, 200]));

        let up = resample_gray(&src, (0.0, 0.0, 4.0, 1.0), (8, 1), GrayMode::BarLum)
            .expect("upsample succeeds");
        assert!(
            up[1] > up[0] && up[2] > up[1] && up[3] > up[2] && up[4] > up[3],
            "upsampled ramp must increase strictly across intermediate subpixel samples: {up:?}"
        );

        let down = resample_gray(&src, (0.0, 0.0, 4.0, 1.0), (2, 1), GrayMode::BarLum)
            .expect("downsample succeeds");
        assert!(
            (down[0] - 50.0).abs() < 0.5 && (down[1] - 200.0).abs() < 0.5,
            "downsampled cells must equal exact box averages (50, 200): {down:?}"
        );
    }

    #[test]
    fn zncc_is_invariant_to_linear_brightness_and_rejects_flat_background() {
        let raw: Vec<f32> = (0..16 * 12)
            .map(|i| {
                if (i % 12) >= 3 && (i % 12) <= 8 {
                    1.0
                } else {
                    0.0
                }
            })
            .collect();
        let patch = Patch::from_raw(12, 16, raw.clone());

        // Dimmed and shifted copy `0.2 + 0.5 * raw` must correlate at ZNCC ~ 1.0.
        let dimmed: Vec<f32> = raw.iter().map(|&v| 0.2 + 0.5 * v).collect();
        let score = zncc_at(&dimmed, 12, 0, 0, &patch);
        assert!(
            (score - 1.0).abs() < 1e-4,
            "ZNCC must be invariant to affine contrast scaling: {score}"
        );

        // Flat background must return 0.0 rather than amplifying floating-point noise.
        let flat = vec![0.15f32; 12 * 16];
        assert_eq!(
            zncc_at(&flat, 12, 0, 0, &patch),
            0.0,
            "flat patch below MIN_PATCH_ENERGY must return 0.0"
        );
    }

    #[test]
    fn encode_and_decode_roundtrip_preserves_patch_zncc() {
        let mk = |w: usize, h: usize, seed: usize| {
            Patch::from_raw(
                w,
                h,
                (0..w * h).map(|i| ((i + seed) % 7) as f32 / 6.0).collect(),
            )
        };
        let bank = StripBank {
            ato: vec![mk(BAR_ATO_W, BAR_GLYPH_H, 1)],
            kai: vec![mk(BAR_KAI_W, BAR_GLYPH_H, 2)],
            bar_digits: std::array::from_fn(|d| vec![mk(BAR_DIGIT_W, BAR_GLYPH_H, d + 3)]),
            num_digits: std::array::from_fn(|d| vec![mk(NUM_DIGIT_W, NUM_DIGIT_H, d + 13)]),
            num_commas: vec![mk(NUM_COMMA_W, NUM_COMMA_H, 25)],
        };
        let (atlas, idx) = bank.encode();
        let mut png = Vec::new();
        image::DynamicImage::ImageLuma8(atlas)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encodes PNG");
        let json = serde_json::to_string(&idx).expect("encodes JSON");
        let decoded = StripBank::decode(&png, &json).expect("decodes StripBank");
        for d in 0..10 {
            let s = zncc_at(
                &bank.num_digits[d][0].raw,
                NUM_DIGIT_W,
                0,
                0,
                &decoded.num_digits[d][0],
            );
            assert!(
                s > 0.999,
                "8-bit PNG atlas roundtrip must preserve digit {d} ZNCC > 0.999, got {s}"
            );
        }

        // Reject overflowing coordinates (`u32::MAX`) and unexpected patch dimensions cleanly.
        let mut bad_overflow = idx.clone();
        bad_overflow.ato[0].x = u32::MAX;
        assert!(StripBank::decode(&png, &serde_json::to_string(&bad_overflow).unwrap()).is_err());

        let mut bad_dim = idx;
        bad_dim.num_digits[0][0].w = 99;
        assert!(StripBank::decode(&png, &serde_json::to_string(&bad_dim).unwrap()).is_err());
    }
}
