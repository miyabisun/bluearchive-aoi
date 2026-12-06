//! Tells which SchaleDB icon a card shows.
//!
//! The game draws the whole SchaleDB icon canvas upright, scaled to
//! `ICON_HEIGHT_RATIO` of the card height and centred on the card. Cards are
//! resampled to a fixed size, so templates are prepared once for any window
//! size. Coarse and fine template matching run as batched zero-mean unit-norm
//! matrix multiplications (GPU compute shader when available, with a SIMD/GEMM
//! CPU fallback).

use std::sync::{
    OnceLock,
    atomic::{AtomicU8, Ordering},
};

use fast_image_resize as fr;
use image::{RgbImage, RgbaImage, imageops::FilterType};
use serde::{Deserialize, Serialize};

use crate::{
    gpu::{Backend, GpuTemplates, TemplateUpload},
    grid::Card,
};

/// Icon canvas height relative to the card height.
const ICON_HEIGHT_RATIO: f32 = 0.933;
/// SchaleDB icon canvas size.
const CANVAS: (u32, u32) = (146, 116);
const FINE_HEIGHT: u32 = 58;
const COARSE_HEIGHT: u32 = 15;
/// Position search in fine pixels around the expected placement.
const SEARCH: u32 = 2;
const SHORTLIST: usize = 12;
/// Template pixels below this alpha are background and ignored.
const OPAQUE: u8 = 230;

/// Global default backend (`0 = Auto`, `1 = Gpu`, `2 = Cpu`).
static DEFAULT_BACKEND: AtomicU8 = AtomicU8::new(0);

/// Sets the default execution backend used by `IconMatcher::identify_looks` and `identify`.
pub fn set_default_backend(backend: Backend) {
    let v = match backend {
        Backend::Auto => 0,
        Backend::Gpu => 1,
        Backend::Cpu => 2,
    };
    DEFAULT_BACKEND.store(v, Ordering::Relaxed);
}

/// Returns the current default execution backend.
pub fn default_backend() -> Backend {
    match DEFAULT_BACKEND.load(Ordering::Relaxed) {
        1 => Backend::Gpu,
        2 => Backend::Cpu,
        _ => Backend::Auto,
    }
}

/// The part of the icon canvas that other drawings cover and the comparison
/// leaves out: from `left` to the right edge and from `top` to the bottom
/// (fractions of the canvas width and height).
#[derive(Debug, Clone, Copy)]
pub struct Mask {
    pub left: f32,
    pub top: f32,
}

/// How rare an item is (SchaleDB's `rarity`), which the game shows in the
/// colour of the card behind its icon: grey, blue, gold, purple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rarity {
    N,
    R,
    SR,
    SSR,
}

/// The chromaticity (each channel's share of the brightness) of the card
/// behind the icon for each rarity: the means over the fixtures on 2026-10-13
/// (110 N, 25 R, 28 SR and 38 SSR cards, each within 0.03 of its own).
const BACKGROUNDS: [(Rarity, Rgb); 4] = [
    (Rarity::N, [0.321, 0.335, 0.344]),
    (Rarity::R, [0.300, 0.334, 0.366]),
    (Rarity::SR, [0.375, 0.345, 0.280]),
    (Rarity::SSR, [0.327, 0.300, 0.373]),
];

/// A background names a rarity when it is at most this share of the distance
/// to the next nearest.
const BACKGROUND_LEAD: f32 = 0.6;

impl Rarity {
    /// The rarity whose card colour `chroma` clearly is.
    pub fn of_background(chroma: Rgb) -> Option<Self> {
        let far = |c: Rgb| (0..3).map(|i| (c[i] - chroma[i]).abs()).sum::<f32>();
        let mut by: Vec<(f32, Self)> = BACKGROUNDS.iter().map(|&(r, c)| (far(c), r)).collect();
        by.sort_by(|a, b| a.0.total_cmp(&b.0));
        (by[0].0 <= BACKGROUND_LEAD * by[1].0).then_some(by[0].1)
    }
}

/// A match is accepted when it is this close and leads the runner-up by `CLOSE.1`,
const CLOSE: (f32, f32) = (0.93, 0.05);
/// or, down to `CLEAR.0`, by a lead that grows on the line from `CLOSE` to
/// `CLEAR` (0.3 at 0.8). Look-alikes (tiers of one material, students' elephs
/// in the same frame) score up to about 0.9, while faint icons such as a
/// written page may score only 0.83 and a titanium spring 0.898 (lead 0.2).
const CLEAR: (f32, f32) = (0.8, 0.3);
/// The only icon left as bright as the card, on a card of its rarity, is taken
/// down to this (a page of the Rohonc codex, a faint drawing, measures 0.795).
const SOLE: f32 = 0.75;
/// Icons that differ only in a detail (a gift box with a "?" or a tick tag, the
/// universal blueprints of two categories) tie overall (lead under `CLOSE.1`);
/// then the winner needs at least `DETAIL.0` overall and, on the pixels where
/// the two icons differ, at least `DETAIL.1` and a lead of `DETAIL.2`.
const DETAIL: (f32, f32, f32) = (0.9, 0.85, 0.08);
/// Most difference in average tint (`Template::tint`) for a match.
const MAX_TINT: f32 = 0.04;
/// Most difference in average brightness (`Template::level`) for a candidate.
const MAX_LEVEL: f32 = 0.07;
/// Two icons differ at a pixel when their channels differ by this much in sum.
const DIFFERENT: f32 = 90.0;

pub type Rgb = [f32; 3];

/// A candidate icon as compared: its index, its score, and the sample and the
/// position it scored at.
type Ranked<'a> = (usize, f32, &'a RgbImage, (u32, u32));

/// A card's icon as `IconMatcher::identify` compares it (see `IconMatcher::look`): its samples at
/// the coarse size and at the fine size a pixel smaller, as measured and larger, and the first
/// rows of each a badge leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    coarse: RgbImage,
    fine: [RgbImage; 3],
    coarse_from: u32,
    from: u32,
}

impl Look {
    /// All the look is, as bytes: two looks alike in these are told apart alike.
    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for picture in std::iter::once(&self.coarse).chain(&self.fine) {
            bytes.extend_from_slice(&picture.width().to_le_bytes());
            bytes.extend_from_slice(&picture.height().to_le_bytes());
            bytes.extend_from_slice(picture.as_raw());
        }
        bytes.extend_from_slice(&self.coarse_from.to_le_bytes());
        bytes.extend_from_slice(&self.from.to_le_bytes());
        bytes
    }
}

/// How far from the icon's drawing a pixel of the card behind it is taken, in
/// template pixels (the drawing's edge blurs, and the match may be a pixel off).
const BACKGROUND_ROOM: i64 = 2;

struct Template {
    width: u32,
    /// Colour of each pixel taking part in the comparison, row by row: packed as
    /// `R | (G << 8) | (B << 16) | (mask ? 0xFF00_0000 : 0)` (4 bytes per pixel).
    rgba: Vec<u32>,
    /// Where the card shows behind the icon, `BACKGROUND_ROOM` from the drawing.
    clear: Vec<bool>,
}

impl Template {
    fn new(icon: &RgbaImage, height: u32, mask: Mask) -> Self {
        let width = scaled_width(height);
        let small = image::imageops::resize(icon, width, height, FilterType::Triangle);
        let covered = |x: u32, y: u32| {
            x as f32 >= mask.left * width as f32 && y as f32 >= mask.top * height as f32
        };
        let rgba: Vec<u32> = small
            .enumerate_pixels()
            .map(|(x, y, p)| {
                if p.0[3] >= OPAQUE && !covered(x, y) {
                    u32::from(p.0[0])
                        | (u32::from(p.0[1]) << 8)
                        | (u32::from(p.0[2]) << 16)
                        | 0xFF00_0000
                } else {
                    0
                }
            })
            .collect();
        let bare = |x: i64, y: i64| {
            let inside = (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y);
            inside && {
                let (x, y) = (x as u32, y as u32);
                small.get_pixel(x, y).0[3] == 0 && !covered(x, y)
            }
        };
        let room = -BACKGROUND_ROOM..=BACKGROUND_ROOM;
        let clear = small
            .enumerate_pixels()
            .map(|(x, y, _)| {
                let (x, y) = (i64::from(x), i64::from(y));
                room.clone()
                    .all(|dy| room.clone().all(|dx| bare(x + dx, y + dy)))
            })
            .collect();
        Self { width, rgba, clear }
    }

    /// Computes `(mean_t, inv_std_t, inv_n, valid)` over all opaque pixels (`from == 0`).
    fn stats(&self) -> [f32; 4] {
        let (mut n, mut st, mut stt) = (0.0f64, 0.0f64, 0.0f64);
        for &p in &self.rgba {
            if (p & 0xFF00_0000) != 0 {
                let (r, g, b) = (
                    f64::from(p & 0xFF),
                    f64::from((p >> 8) & 0xFF),
                    f64::from((p >> 16) & 0xFF),
                );
                n += 3.0;
                st += r + g + b;
                stt += r * r + g * g + b * b;
            }
        }
        let var_t = stt - st * st / n.max(1.0);
        if n < 30.0 || var_t <= 0.0 {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [
                (st / n) as f32,
                (1.0 / var_t.sqrt()) as f32,
                (1.0 / n) as f32,
                1.0,
            ]
        }
    }

    /// The chromaticity of the card behind the icon placed at `(ox, oy)`, from
    /// template row `from` down; none where too little of it shows.
    fn background(&self, image: &RgbImage, ox: u32, oy: u32, from: u32) -> Option<Rgb> {
        let (mut sum, mut n) = ([0.0f32; 3], 0u32);
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let w = self.width as usize;
        for (i, &c) in self
            .clear
            .iter()
            .enumerate()
            .skip((from * self.width) as usize)
        {
            if c {
                let (x, y) = (i % w, i / w);
                let off = (oy as usize + y) * stride + (ox as usize + x) * 3;
                sum[0] += f32::from(raw[off]);
                sum[1] += f32::from(raw[off + 1]);
                sum[2] += f32::from(raw[off + 2]);
                n += 1;
            }
        }
        let total: f32 = sum.iter().sum();
        (n >= 20 && total > 0.0).then(|| sum.map(|c| c / total))
    }

    #[inline]
    fn at(&self, x: u32, y: u32) -> Option<Rgb> {
        let p = self.rgba[(y * self.width + x) as usize];
        ((p & 0xFF00_0000) != 0).then(|| {
            [
                f32::from((p & 0xFF) as u8),
                f32::from(((p >> 8) & 0xFF) as u8),
                f32::from(((p >> 16) & 0xFF) as u8),
            ]
        })
    }

    /// How far the average hue of `image` under the icon is from the icon's own.
    fn tint(&self, image: &RgbImage, ox: u32, oy: u32, from: u32) -> f32 {
        let (mut tpl_sum, mut img_sum) = ([0.0f32; 3], [0.0f32; 3]);
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let width = self.width as usize;
        for (i, &pt) in self
            .rgba
            .iter()
            .enumerate()
            .skip((from * self.width) as usize)
        {
            if (pt & 0xFF00_0000) != 0 {
                let (x, y) = (i % width, i / width);
                let off = (oy as usize + y) * stride + (ox as usize + x) * 3;
                tpl_sum[0] += f32::from((pt & 0xFF) as u8);
                tpl_sum[1] += f32::from(((pt >> 8) & 0xFF) as u8);
                tpl_sum[2] += f32::from(((pt >> 16) & 0xFF) as u8);
                img_sum[0] += f32::from(raw[off]);
                img_sum[1] += f32::from(raw[off + 1]);
                img_sum[2] += f32::from(raw[off + 2]);
            }
        }
        let share = |v: [f32; 3]| {
            let sum = v.iter().sum::<f32>().max(1.0);
            v.map(|c| c / sum)
        };
        let (tpl_share, img_share) = (share(tpl_sum), share(img_sum));
        (0..3).map(|c| (tpl_share[c] - img_share[c]).abs()).sum()
    }

    /// How far the average brightness of `image` under the icon is from the
    /// icon's own, as a share of full brightness.
    fn level(&self, image: &RgbImage, ox: u32, oy: u32, from: u32) -> f32 {
        let (mut tpl_sum, mut img_sum, mut count) = (0.0f32, 0.0f32, 0.0f32);
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let width = self.width as usize;
        for (i, &pt) in self
            .rgba
            .iter()
            .enumerate()
            .skip((from * self.width) as usize)
        {
            if (pt & 0xFF00_0000) != 0 {
                let (x, y) = (i % width, i / width);
                let off = (oy as usize + y) * stride + (ox as usize + x) * 3;
                tpl_sum += f32::from((pt & 0xFF) as u8)
                    + f32::from(((pt >> 8) & 0xFF) as u8)
                    + f32::from(((pt >> 16) & 0xFF) as u8);
                img_sum += f32::from(raw[off]) + f32::from(raw[off + 1]) + f32::from(raw[off + 2]);
                count += 3.0;
            }
        }
        ((tpl_sum - img_sum) / count.max(1.0) / 255.0).abs()
    }

    /// Similarity with `image` placed at `(ox, oy)`, from template row `from` down.
    fn score(&self, image: &RgbImage, ox: u32, oy: u32, from: u32) -> f32 {
        let (mut n, mut st, mut si, mut stt, mut sii, mut sti) =
            (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let w = self.width as usize;
        for (i, &pt) in self
            .rgba
            .iter()
            .enumerate()
            .skip((from * self.width) as usize)
        {
            if (pt & 0xFF00_0000) != 0 {
                let (x, y) = (i % w, i / w);
                let off = (oy as usize + y) * stride + (ox as usize + x) * 3;
                let tr = f32::from((pt & 0xFF) as u8);
                let tg = f32::from(((pt >> 8) & 0xFF) as u8);
                let tb = f32::from(((pt >> 16) & 0xFF) as u8);
                let ir = f32::from(raw[off]);
                let ig = f32::from(raw[off + 1]);
                let ib = f32::from(raw[off + 2]);
                n += 3.0;
                st += tr + tg + tb;
                si += ir + ig + ib;
                stt += tr * tr + tg * tg + tb * tb;
                sii += ir * ir + ig * ig + ib * ib;
                sti += tr * ir + tg * ig + tb * ib;
            }
        }
        let var_t = stt - st * st / n;
        let var_i = sii - si * si / n;
        if n < 30.0 || var_t <= 0.0 || var_i <= 0.0 {
            return -1.0;
        }
        (sti - st * si / n) / (var_t * var_i).sqrt()
    }
}

/// Normalized cross-correlation of paired template and image colours.
fn ncc(pairs: impl Iterator<Item = (Rgb, [u8; 3])>) -> f32 {
    let (mut n, mut st, mut si, mut stt, mut sii, mut sti) = (0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (t, p) in pairs {
        for c in 0..3 {
            let (a, b) = (t[c], f32::from(p[c]));
            n += 1.0;
            st += a;
            si += b;
            stt += a * a;
            sii += b * b;
            sti += a * b;
        }
    }
    let var_t = stt - st * st / n;
    let var_i = sii - si * si / n;
    if n < 30.0 || var_t <= 0.0 || var_i <= 0.0 {
        return -1.0;
    }
    (sti - st * si / n) / (var_t * var_i).sqrt()
}

/// The lead a match of `score` needs over the runner-up: `CLOSE.1` from
/// `CLOSE.0` up, growing on a line to `CLEAR.1` at `CLEAR.0`.
fn needed_lead(score: f32) -> f32 {
    let t = ((CLOSE.0 - score) / (CLOSE.0 - CLEAR.0)).clamp(0.0, 1.0);
    CLOSE.1 + t * (CLEAR.1 - CLOSE.1)
}

const fn scaled_width(height: u32) -> u32 {
    (height * CANVAS.0 + CANVAS.1 / 2) / CANVAS.1
}

const COARSE_W: u32 = scaled_width(COARSE_HEIGHT);
const COARSE_PIXELS: usize = (COARSE_W * COARSE_HEIGHT) as usize;
const COARSE_DIMS: usize = COARSE_PIXELS * 3;
const COARSE_MASK_WORDS: usize = COARSE_PIXELS.div_ceil(32);

const FINE_W: u32 = scaled_width(FINE_HEIGHT);
const FINE_PIXELS: usize = (FINE_W * FINE_HEIGHT) as usize;
const FINE_DIMS: usize = FINE_PIXELS * 3;

/// Pre-normalized contiguous coarse matrices and compact fine metadata for batched GEMM.
struct BatchedData {
    /// Zero-mean, unit-L2-norm coarse templates `[T, COARSE_DIMS]`.
    coarse_t_hat: Vec<f32>,
    /// Binary per-pixel mask `[T, COARSE_PIXELS]` (`1.0` opaque, `0.0` masked) for CPU SGEMM.
    coarse_mask_px: Vec<f32>,
    /// Bitpacked coarse mask `[T, COARSE_MASK_WORDS]` for GPU compute shader.
    coarse_mask_bits: Vec<u32>,
    /// `[inv_n, valid_flag]` per coarse template.
    coarse_meta: Vec<[f32; 2]>,
    /// Contiguous packed RGBA8 fine templates `[T * FINE_PIXELS]` for GPU upload.
    fine_rgba: Vec<u32>,
    /// `[mean_t, inv_std_t, inv_n, valid_flag]` per fine template.
    fine_meta: Vec<[f32; 4]>,
}

impl BatchedData {
    fn build(coarse: &[Template], fine: &[Template]) -> Self {
        let t_count = coarse.len();
        let mut coarse_t_hat = vec![0.0f32; t_count * COARSE_DIMS];
        let mut coarse_mask_px = vec![0.0f32; t_count * COARSE_PIXELS];
        let mut coarse_mask_bits = vec![0u32; t_count * COARSE_MASK_WORDS];
        let mut coarse_meta = Vec::with_capacity(t_count);

        for (ti, tpl) in coarse.iter().enumerate() {
            let [mean_t, inv_std_t, inv_n, valid] = tpl.stats();
            coarse_meta.push([inv_n, valid]);
            if valid > 0.5 {
                let hat_row = &mut coarse_t_hat[ti * COARSE_DIMS..(ti + 1) * COARSE_DIMS];
                let mask_row = &mut coarse_mask_px[ti * COARSE_PIXELS..(ti + 1) * COARSE_PIXELS];
                let bits_row =
                    &mut coarse_mask_bits[ti * COARSE_MASK_WORDS..(ti + 1) * COARSE_MASK_WORDS];
                for (p, &pt) in tpl.rgba.iter().enumerate() {
                    if (pt & 0xFF00_0000) != 0 {
                        let r = f32::from((pt & 0xFF) as u8);
                        let g = f32::from(((pt >> 8) & 0xFF) as u8);
                        let b = f32::from(((pt >> 16) & 0xFF) as u8);
                        hat_row[p * 3] = (r - mean_t) * inv_std_t;
                        hat_row[p * 3 + 1] = (g - mean_t) * inv_std_t;
                        hat_row[p * 3 + 2] = (b - mean_t) * inv_std_t;
                        mask_row[p] = 1.0;
                        bits_row[p / 32] |= 1u32 << (p % 32);
                    }
                }
            }
        }

        let mut fine_rgba = Vec::with_capacity(t_count * FINE_PIXELS);
        let mut fine_meta = Vec::with_capacity(t_count);
        for tpl in fine {
            fine_rgba.extend_from_slice(&tpl.rgba);
            fine_meta.push(tpl.stats());
        }

        Self {
            coarse_t_hat,
            coarse_mask_px,
            coarse_mask_bits,
            coarse_meta,
            fine_rgba,
            fine_meta,
        }
    }
}

pub struct IconMatcher {
    coarse: Vec<Template>,
    fine: Vec<Template>,
    /// The rarity of each icon's items, where they agree.
    rarity: Vec<Option<Rarity>>,
    batched: BatchedData,
    gpu: OnceLock<Option<GpuTemplates>>,
}

/// Builds `Template`s in parallel across available CPU cores.
fn build_templates(icons: &[RgbaImage], height: u32, mask: Mask) -> Vec<Template> {
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    if icons.len() <= 8 || threads <= 1 {
        return icons
            .iter()
            .map(|i| Template::new(i, height, mask))
            .collect();
    }
    let chunk_size = icons.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = icons
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|i| Template::new(i, height, mask))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("template builder worker panicked"))
            .collect()
    })
}

/// Packs an `RgbImage` into `u32` RGBA8 (`R | G<<8 | B<<16`) for GPU upload.
fn pack_rgb_u32(image: &RgbImage, out: &mut Vec<u32>) {
    for &[r, g, b] in image.as_raw().as_chunks::<3>().0 {
        out.push(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16));
    }
}

/// Runs CPU batched coarse NCC via `matrixmultiply::sgemm`.
fn cpu_coarse_scores(batched: &BatchedData, looks: &[&Look]) -> Vec<f32> {
    let t_count = batched.coarse_meta.len();
    let b_count = looks.len();
    if t_count == 0 || b_count == 0 {
        return Vec::new();
    }
    // Pack X_rgb as [COARSE_DIMS, B] (column-major per card) and X_stats as [COARSE_PIXELS, 2*B].
    let mut x_rgb = vec![0.0f32; COARSE_DIMS * b_count];
    let mut x_stats = vec![0.0f32; COARSE_PIXELS * b_count * 2];
    for (card_i, look) in looks.iter().enumerate() {
        let raw = look.coarse.as_raw();
        for (px_i, &[r, g, b]) in raw.as_chunks::<3>().0.iter().enumerate() {
            let (rf, gf, bf) = (f32::from(r), f32::from(g), f32::from(b));
            x_rgb[(px_i * 3) * b_count + card_i] = rf;
            x_rgb[(px_i * 3 + 1) * b_count + card_i] = gf;
            x_rgb[(px_i * 3 + 2) * b_count + card_i] = bf;
            x_stats[px_i * (2 * b_count) + card_i] = rf + gf + bf;
            x_stats[px_i * (2 * b_count) + b_count + card_i] = rf * rf + gf * gf + bf * bf;
        }
    }
    let mut dots = vec![0.0f32; t_count * b_count];
    let mut stats = vec![0.0f32; t_count * 2 * b_count];
    // SAFETY: All matrix pointers and strides match the allocated `Vec<f32>` bounds.
    unsafe {
        matrixmultiply::sgemm(
            t_count,
            COARSE_DIMS,
            b_count,
            1.0,
            batched.coarse_t_hat.as_ptr(),
            COARSE_DIMS as isize,
            1,
            x_rgb.as_ptr(),
            b_count as isize,
            1,
            0.0,
            dots.as_mut_ptr(),
            b_count as isize,
            1,
        );
        matrixmultiply::sgemm(
            t_count,
            COARSE_PIXELS,
            2 * b_count,
            1.0,
            batched.coarse_mask_px.as_ptr(),
            COARSE_PIXELS as isize,
            1,
            x_stats.as_ptr(),
            (2 * b_count) as isize,
            1,
            0.0,
            stats.as_mut_ptr(),
            (2 * b_count) as isize,
            1,
        );
    }
    // Transpose to [B, T] layout matching GPU output.
    let mut out = vec![-1.0f32; b_count * t_count];
    for t in 0..t_count {
        let [inv_n, valid] = batched.coarse_meta[t];
        if valid < 0.5 {
            continue;
        }
        let dot_row = &dots[t * b_count..(t + 1) * b_count];
        let stat_row = &stats[t * 2 * b_count..(t + 1) * 2 * b_count];
        for b in 0..b_count {
            let s1 = stat_row[b];
            let s2 = stat_row[b_count + b];
            let var_i = s2 - s1 * s1 * inv_n;
            if var_i > 0.0 {
                out[b * t_count + t] = dot_row[b] / var_i.sqrt();
            }
        }
    }
    out
}

/// Evaluates fine NCC for one card's shortlisted templates over `positions` (`(sample_ref, ox, oy)`)
/// using L2-resident pre-normalized matrices and `matrixmultiply::sgemm`.
fn cpu_fine_gemm(
    fine: &[Template],
    fine_meta: &[[f32; 4]],
    shortlist: &[usize],
    patches: &[(&RgbImage, u32, u32)],
) -> Vec<f32> {
    let rows = shortlist.len();
    let cols = patches.len();
    if rows == 0 || cols == 0 {
        return Vec::new();
    }
    let mut t_hat = vec![0.0f32; rows * FINE_DIMS];
    let mut m_px = vec![0.0f32; rows * FINE_PIXELS];
    for (row_idx, &ti) in shortlist.iter().enumerate() {
        let [mean_t, inv_std_t, _, valid] = fine_meta[ti];
        if valid < 0.5 {
            continue;
        }
        let hat = &mut t_hat[row_idx * FINE_DIMS..(row_idx + 1) * FINE_DIMS];
        let mask = &mut m_px[row_idx * FINE_PIXELS..(row_idx + 1) * FINE_PIXELS];
        for (px_i, &pt) in fine[ti].rgba.iter().enumerate() {
            if (pt & 0xFF00_0000) != 0 {
                hat[px_i * 3] = (f32::from((pt & 0xFF) as u8) - mean_t) * inv_std_t;
                hat[px_i * 3 + 1] = (f32::from(((pt >> 8) & 0xFF) as u8) - mean_t) * inv_std_t;
                hat[px_i * 3 + 2] = (f32::from(((pt >> 16) & 0xFF) as u8) - mean_t) * inv_std_t;
                mask[px_i] = 1.0;
            }
        }
    }
    let mut x_rgb = vec![0.0f32; FINE_DIMS * cols];
    let mut x_stats = vec![0.0f32; FINE_PIXELS * 2 * cols];
    let fw = FINE_W as usize;
    let fh = FINE_HEIGHT as usize;
    for (col, &(img, ox, oy)) in patches.iter().enumerate() {
        let raw = img.as_raw();
        let stride = img.width() as usize * 3;
        for py in 0..fh {
            let row = &raw[(oy as usize + py) * stride + ox as usize * 3
                ..(oy as usize + py) * stride + (ox as usize + fw) * 3];
            for (px_i, &[red, green, blue]) in row.as_chunks::<3>().0.iter().enumerate() {
                let pixel = py * fw + px_i;
                let (rf, gf, bf) = (f32::from(red), f32::from(green), f32::from(blue));
                x_rgb[(pixel * 3) * cols + col] = rf;
                x_rgb[(pixel * 3 + 1) * cols + col] = gf;
                x_rgb[(pixel * 3 + 2) * cols + col] = bf;
                x_stats[pixel * (2 * cols) + col] = rf + gf + bf;
                x_stats[pixel * (2 * cols) + cols + col] = rf * rf + gf * gf + bf * bf;
            }
        }
    }
    let mut dots = vec![0.0f32; rows * cols];
    let mut stats = vec![0.0f32; rows * 2 * cols];
    // SAFETY: All matrix pointers and strides match the allocated `Vec<f32>` bounds.
    unsafe {
        matrixmultiply::sgemm(
            rows,
            FINE_DIMS,
            cols,
            1.0,
            t_hat.as_ptr(),
            FINE_DIMS as isize,
            1,
            x_rgb.as_ptr(),
            cols as isize,
            1,
            0.0,
            dots.as_mut_ptr(),
            cols as isize,
            1,
        );
        matrixmultiply::sgemm(
            rows,
            FINE_PIXELS,
            2 * cols,
            1.0,
            m_px.as_ptr(),
            FINE_PIXELS as isize,
            1,
            x_stats.as_ptr(),
            (2 * cols) as isize,
            1,
            0.0,
            stats.as_mut_ptr(),
            (2 * cols) as isize,
            1,
        );
    }
    let mut scores = vec![-1.0f32; rows * cols];
    for (row_idx, &ti) in shortlist.iter().enumerate() {
        let [_, _, inv_n, valid] = fine_meta[ti];
        if valid < 0.5 {
            continue;
        }
        let dot_row = &dots[row_idx * cols..(row_idx + 1) * cols];
        let stat_row = &stats[row_idx * 2 * cols..(row_idx + 1) * 2 * cols];
        let out_row = &mut scores[row_idx * cols..(row_idx + 1) * cols];
        for col in 0..cols {
            let s1 = stat_row[col];
            let s2 = stat_row[cols + col];
            let var_i = s2 - s1 * s1 * inv_n;
            if var_i > 0.0 {
                out_row[col] = dot_row[col] / var_i.sqrt();
            }
        }
    }
    scores
}

impl IconMatcher {
    /// Templates of `icons` and their `rarity`, leaving out the canvas part
    /// under `mask`.
    pub fn new(icons: &[RgbaImage], rarity: Vec<Option<Rarity>>, mask: Mask) -> Self {
        let coarse = build_templates(icons, COARSE_HEIGHT, mask);
        let fine = build_templates(icons, FINE_HEIGHT, mask);
        let batched = BatchedData::build(&coarse, &fine);
        Self {
            rarity,
            coarse,
            fine,
            batched,
            gpu: OnceLock::new(),
        }
    }

    /// Pre-uploads coarse and fine templates to GPU memory so the first matched frame pays no
    /// upload latency. Returns `true` if the GPU backend is ready.
    pub fn warm_gpu(&self) -> bool {
        self.gpu_templates().is_some()
    }

    fn gpu_templates(&self) -> Option<&GpuTemplates> {
        self.gpu
            .get_or_init(|| {
                GpuTemplates::upload(&TemplateUpload {
                    num_templates: self.coarse.len(),
                    coarse_pixels: COARSE_PIXELS,
                    mask_words: COARSE_MASK_WORDS,
                    coarse_t_hat: &self.batched.coarse_t_hat,
                    coarse_mask_bits: &self.batched.coarse_mask_bits,
                    coarse_meta: &self.batched.coarse_meta,
                    fine_size: (FINE_W, FINE_HEIGHT),
                    fine_rgba: &self.batched.fine_rgba,
                    fine_meta: &self.batched.fine_meta,
                })
            })
            .as_ref()
    }

    /// The card's icon area at SchaleDB's canvas size, for making the icon of an
    /// item SchaleDB lacks.
    pub fn canvas(image: &RgbImage, card: &Card) -> RgbImage {
        Self::sample(image, card, CANVAS.1, 0)
    }

    /// The card area where the icon sits, resampled so the icon is `height` tall,
    /// with `margin` extra pixels on every side for the position search.
    fn sample(image: &RgbImage, card: &Card, height: u32, margin: u32) -> RgbImage {
        let width = scaled_width(height);
        let scale = card.height as f32 * ICON_HEIGHT_RATIO / height as f32;
        let (out_w, out_h) = (width + 2 * margin, height + 2 * margin);
        let x0 = card.center_x() - out_w as f32 * scale / 2.0;
        let y0 = card.center_y() - out_h as f32 * scale / 2.0;
        let (cx, cy) = (x0.round().max(0.0) as u32, y0.round().max(0.0) as u32);
        let crop_w = ((out_w as f32 * scale).round() as u32)
            .min(image.width().saturating_sub(cx))
            .max(1);
        let crop_h = ((out_h as f32 * scale).round() as u32)
            .min(image.height().saturating_sub(cy))
            .max(1);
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
        let mut scaled = fr::images::Image::new(out_w, out_h, fr::PixelType::U8x3);
        let options = fr::ResizeOptions::new()
            .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Bilinear))
            .crop(
                f64::from(cx),
                f64::from(cy),
                f64::from(crop_w),
                f64::from(crop_h),
            );
        RESIZER.with(|resizer| {
            resizer
                .borrow_mut()
                .resize(&source, &mut scaled, &options)
                .expect("the same pixel type in and out");
        });
        RgbImage::from_raw(out_w, out_h, scaled.into_vec()).expect("the buffer is the size asked")
    }

    /// The first template row (of a template `height` tall) below image row
    /// `hidden`, plus `margin` rows for the position search.
    fn first_visible_row(card: &Card, hidden: Option<u32>, height: u32, margin: u32) -> u32 {
        let Some(hidden) = hidden else { return 0 };
        let canvas = card.height as f32 * ICON_HEIGHT_RATIO;
        let canvas_top = card.center_y() - canvas / 2.0;
        let rows = ((hidden as f32 - canvas_top) / canvas * height as f32)
            .ceil()
            .max(0.0);
        (rows as u32 + margin).min(height)
    }

    /// The icon among `candidates` that the card clearly shows, or else the icons it
    /// could be (none when nothing is close). Image rows above `hidden` (a badge
    /// over the icon) are left out.
    pub fn identify(
        &self,
        image: &RgbImage,
        card: &Card,
        hidden: Option<u32>,
        candidates: &[usize],
    ) -> Result<usize, Vec<usize>> {
        self.identify_look(&Self::look(image, card, hidden), candidates)
    }

    /// What `identify` compares of the card: all it tells the card apart by, so two cards of the
    /// same look are told apart alike.
    pub fn look(image: &RgbImage, card: &Card, hidden: Option<u32>) -> Look {
        // Fine detail (a page of writing) suffers from a pixel's error in the measured
        // card height, so the card is also sampled a pixel smaller and larger.
        let fine = [-1i32, 0, 1].map(|d| {
            let card = Card {
                height: card.height.saturating_add_signed(d),
                ..*card
            };
            Self::sample(image, &card, FINE_HEIGHT, SEARCH)
        });
        Look {
            coarse: Self::sample(image, card, COARSE_HEIGHT, 0),
            fine,
            coarse_from: Self::first_visible_row(card, hidden, COARSE_HEIGHT, 1),
            from: Self::first_visible_row(card, hidden, FINE_HEIGHT, SEARCH),
        }
    }

    /// `identify` on a single card's `look`.
    pub fn identify_look(&self, look: &Look, candidates: &[usize]) -> Result<usize, Vec<usize>> {
        self.identify_looks_with_backend(std::slice::from_ref(look), candidates, default_backend())
            .into_iter()
            .next()
            .unwrap_or_else(|| Err(Vec::new()))
    }

    /// Batched `identify` across multiple cards' `looks` using the current default backend.
    pub fn identify_looks(
        &self,
        looks: &[Look],
        candidates: &[usize],
    ) -> Vec<Result<usize, Vec<usize>>> {
        self.identify_looks_with_backend(looks, candidates, default_backend())
    }

    /// Batched `identify` across multiple cards' `looks` using an explicit `backend`.
    pub fn identify_looks_with_backend(
        &self,
        looks: &[Look],
        candidates: &[usize],
        backend: Backend,
    ) -> Vec<Result<usize, Vec<usize>>> {
        if looks.is_empty() {
            return Vec::new();
        }
        let mut results: Vec<Option<Result<usize, Vec<usize>>>> = vec![None; looks.len()];
        let mut std_indices = Vec::new();
        let mut std_looks: Vec<&Look> = Vec::new();
        let mut badged_indices = Vec::new();
        for (idx, look) in looks.iter().enumerate() {
            if look.coarse_from == 0 && look.from == 0 {
                std_indices.push(idx);
                std_looks.push(look);
            } else {
                badged_indices.push(idx);
            }
        }
        if !badged_indices.is_empty() {
            let badged_results: Vec<Result<usize, Vec<usize>>> = if badged_indices.len() <= 2 {
                badged_indices
                    .iter()
                    .map(|&idx| self.identify_look_scalar(&looks[idx], candidates))
                    .collect()
            } else {
                let threads =
                    std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
                let chunk = badged_indices.len().div_ceil(threads).max(1);
                std::thread::scope(|scope| {
                    let handles: Vec<_> = badged_indices
                        .chunks(chunk)
                        .map(|part| {
                            scope.spawn(move || {
                                part.iter()
                                    .map(|&idx| self.identify_look_scalar(&looks[idx], candidates))
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .flat_map(|h| h.join().expect("badged card worker panicked"))
                        .collect()
                })
            };
            for (idx, res) in badged_indices.into_iter().zip(badged_results) {
                results[idx] = Some(res);
            }
        }
        if !std_looks.is_empty() {
            let gpu = match backend {
                Backend::Cpu => None,
                Backend::Auto | Backend::Gpu => self.gpu_templates(),
            };
            let batch_results = if let Some(gpu) = gpu {
                self.identify_batch_gpu(gpu, &std_looks, candidates)
                    .unwrap_or_else(|_| self.identify_batch_cpu(&std_looks, candidates))
            } else {
                self.identify_batch_cpu(&std_looks, candidates)
            };
            for (idx, res) in std_indices.into_iter().zip(batch_results) {
                results[idx] = Some(res);
            }
        }
        results
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(Vec::new())))
            .collect()
    }

    /// Builds each card's fine shortlist from a `[B * T]` coarse score matrix.
    fn shortlists_from_scores(
        &self,
        num_cards: usize,
        coarse_scores: &[f32],
        candidates: &[usize],
    ) -> Vec<Vec<usize>> {
        let t_count = self.coarse.len();
        (0..num_cards)
            .map(|b| {
                let row = &coarse_scores[b * t_count..(b + 1) * t_count];
                let (mut unscored, mut scored): (Vec<usize>, Vec<(usize, f32)>) =
                    (Vec::new(), Vec::with_capacity(candidates.len()));
                for &i in candidates {
                    let s = row[i];
                    if s <= -1.0 {
                        unscored.push(i);
                    } else {
                        scored.push((i, s));
                    }
                }
                scored.sort_by(|a, b| b.1.total_cmp(&a.1));
                scored.truncate(SHORTLIST);
                let mut list: Vec<usize> = scored.into_iter().map(|(i, _)| i).collect();
                list.extend(unscored);
                list
            })
            .collect()
    }

    /// Runs GPU coarse scoring across `looks` and returns each card's shortlisted template indices.
    fn gpu_coarse_shortlists(
        &self,
        gpu: &GpuTemplates,
        looks: &[&Look],
        candidates: &[usize],
    ) -> Result<Vec<Vec<usize>>, String> {
        let b_count = looks.len();
        let mut x_rgb = Vec::with_capacity(b_count * COARSE_DIMS);
        let mut x_px = Vec::with_capacity(b_count * COARSE_PIXELS);
        for look in looks {
            for &[r, g, b] in look.coarse.as_raw().as_chunks::<3>().0 {
                let (rf, gf, bf) = (f32::from(r), f32::from(g), f32::from(b));
                x_rgb.push(rf);
                x_rgb.push(gf);
                x_rgb.push(bf);
                x_px.push([rf + gf + bf, rf * rf + gf * gf + bf * bf]);
            }
        }
        let coarse_scores = gpu.score_coarse(b_count, &x_rgb, &x_px)?;
        Ok(self.shortlists_from_scores(b_count, &coarse_scores, candidates))
    }

    /// GPU-accelerated batched coarse + fine identification for `from == 0` cards.
    fn identify_batch_gpu(
        &self,
        gpu: &GpuTemplates,
        looks: &[&Look],
        candidates: &[usize],
    ) -> Result<Vec<Result<usize, Vec<usize>>>, String> {
        let b_count = looks.len();
        let shortlists = self.gpu_coarse_shortlists(gpu, looks, candidates)?;

        // Pass 1: all 25 positions at measured scale (`samples[1]`).
        let (sw, sh) = looks[0].fine[1].dimensions();
        let mut mid_samples = Vec::with_capacity(b_count * (sw * sh) as usize);
        for look in looks {
            pack_rgb_u32(&look.fine[1], &mut mid_samples);
        }
        let pos_count = (2 * SEARCH + 1) as usize;
        let positions_per_tpl = pos_count * pos_count;
        let total_pairs: usize = shortlists.iter().map(Vec::len).sum();
        let mut pass1_jobs = Vec::with_capacity(total_pairs * positions_per_tpl);
        for (b, shortlist) in shortlists.iter().enumerate() {
            for &tpl in shortlist {
                for oy in 0..=2 * SEARCH {
                    for ox in 0..=2 * SEARCH {
                        pass1_jobs.push([b as u32, tpl as u32, ox, oy]);
                    }
                }
            }
        }
        let pass1_scores = gpu.score_fine((sw, sh), &mid_samples, &pass1_jobs)?;

        // Best position per `(card, shortlist_slot)` at scale 0.
        let mut best_mid: Vec<(f32, u32, u32)> = Vec::with_capacity(total_pairs);
        let mut cursor = 0usize;
        for _ in 0..total_pairs {
            let mut best = (f32::MIN, 0u32, 0u32);
            for oy in 0..=2 * SEARCH {
                for ox in 0..=2 * SEARCH {
                    let s = pass1_scores[cursor];
                    cursor += 1;
                    if s > best.0 {
                        best = (s, ox, oy);
                    }
                }
            }
            best_mid.push(best);
        }

        // Pass 2: refined 3x3 search around `(bx, by)` on `samples[0]` and `samples[2]`.
        let mut alt_samples = Vec::with_capacity(2 * b_count * (sw * sh) as usize);
        for look in looks {
            pack_rgb_u32(&look.fine[0], &mut alt_samples);
            pack_rgb_u32(&look.fine[2], &mut alt_samples);
        }
        let mut pass2_jobs = Vec::with_capacity(total_pairs * 18);
        let mut pass2_spans: Vec<(usize, usize)> = Vec::with_capacity(total_pairs);
        let mut pair_idx = 0usize;
        for (b, shortlist) in shortlists.iter().enumerate() {
            for &tpl in shortlist {
                let (_, bx, by) = best_mid[pair_idx];
                pair_idx += 1;
                let start = pass2_jobs.len();
                for s_off in 0u32..2 {
                    let sample_idx = (b as u32) * 2 + s_off;
                    for oy in by.saturating_sub(1)..=(by + 1).min(2 * SEARCH) {
                        for ox in bx.saturating_sub(1)..=(bx + 1).min(2 * SEARCH) {
                            pass2_jobs.push([sample_idx, tpl as u32, ox, oy]);
                        }
                    }
                }
                pass2_spans.push((start, pass2_jobs.len()));
            }
        }
        let pass2_scores = gpu.score_fine((sw, sh), &alt_samples, &pass2_jobs)?;

        // Assemble final `Ranked` lists and apply identical post-ranking decision rules.
        let mut ranked_per_card: Vec<Vec<Ranked<'_>>> = Vec::with_capacity(b_count);
        let mut pair_cursor = 0usize;
        for (b, shortlist) in shortlists.iter().enumerate() {
            let samples = &looks[b].fine;
            let mut ranked: Vec<Ranked<'_>> = Vec::with_capacity(shortlist.len());
            for &tpl in shortlist {
                let (mut best_score, mut bx, mut by) = best_mid[pair_cursor];
                let mut best_sample = &samples[1];
                let (p_start, p_end) = pass2_spans[pair_cursor];
                pair_cursor += 1;
                for j in p_start..p_end {
                    let s = pass2_scores[j];
                    if s > best_score {
                        let job = pass2_jobs[j];
                        best_score = s;
                        best_sample = if (job[0] & 1) == 0 {
                            &samples[0]
                        } else {
                            &samples[2]
                        };
                        bx = job[2];
                        by = job[3];
                    }
                }
                ranked.push((tpl, best_score, best_sample, (bx, by)));
            }
            ranked_per_card.push(ranked);
        }
        Ok(self.decide_batch(ranked_per_card))
    }

    fn decide_batch(
        &self,
        ranked_per_card: Vec<Vec<Ranked<'_>>>,
    ) -> Vec<Result<usize, Vec<usize>>> {
        let count = ranked_per_card.len();
        let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        if count <= 2 || threads <= 1 {
            ranked_per_card
                .into_iter()
                .map(|r| self.decide_ranked(r, 0))
                .collect()
        } else {
            let chunk = count.div_ceil(threads).max(1);
            std::thread::scope(|scope| {
                let handles: Vec<_> = ranked_per_card
                    .chunks(chunk)
                    .map(|part| {
                        scope.spawn(move || {
                            part.iter()
                                .map(|r| self.decide_ranked(r.clone(), 0))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("decide_ranked worker panicked"))
                    .collect()
            })
        }
    }

    /// CPU GEMM fallback for batched coarse + fine identification (`from == 0`).
    fn identify_batch_cpu(
        &self,
        looks: &[&Look],
        candidates: &[usize],
    ) -> Vec<Result<usize, Vec<usize>>> {
        let b_count = looks.len();
        let coarse_scores = cpu_coarse_scores(&self.batched, looks);
        let shortlists = self.shortlists_from_scores(b_count, &coarse_scores, candidates);

        let solve_one = |b: usize| -> Result<usize, Vec<usize>> {
            let samples = &looks[b].fine;
            let shortlist = &shortlists[b];
            if shortlist.is_empty() {
                return Err(Vec::new());
            }
            let mut mid_patches = Vec::with_capacity(25);
            for oy in 0..=2 * SEARCH {
                for ox in 0..=2 * SEARCH {
                    mid_patches.push((&samples[1], ox, oy));
                }
            }
            let mid_scores =
                cpu_fine_gemm(&self.fine, &self.batched.fine_meta, shortlist, &mid_patches);
            let m1 = mid_patches.len();
            let mut bests: Vec<(f32, &RgbImage, (u32, u32))> = Vec::with_capacity(shortlist.len());
            // Collect unique `(scale_idx, ox, oy)` patches needed for refined pass.
            let mut alt_patches: Vec<(&RgbImage, u32, u32)> = Vec::new();
            let mut alt_keys: Vec<(usize, u32, u32)> = Vec::new();
            let mut needed: Vec<Vec<usize>> = Vec::with_capacity(shortlist.len());
            for row_idx in 0..shortlist.len() {
                let mut best = (f32::MIN, &samples[1], (0u32, 0u32));
                for (col, &(_, ox, oy)) in mid_patches.iter().enumerate() {
                    let s = mid_scores[row_idx * m1 + col];
                    if s > best.0 {
                        best = (s, &samples[1], (ox, oy));
                    }
                }
                let (bx, by) = best.2;
                let mut indices = Vec::with_capacity(18);
                for scale_idx in [0usize, 2usize] {
                    for oy in by.saturating_sub(1)..=(by + 1).min(2 * SEARCH) {
                        for ox in bx.saturating_sub(1)..=(bx + 1).min(2 * SEARCH) {
                            let key = (scale_idx, ox, oy);
                            let pos = if let Some(p) = alt_keys.iter().position(|&k| k == key) {
                                p
                            } else {
                                let p = alt_keys.len();
                                alt_keys.push(key);
                                alt_patches.push((&samples[scale_idx], ox, oy));
                                p
                            };
                            indices.push(pos);
                        }
                    }
                }
                bests.push(best);
                needed.push(indices);
            }
            let alt_scores =
                cpu_fine_gemm(&self.fine, &self.batched.fine_meta, shortlist, &alt_patches);
            let m2 = alt_patches.len();
            let mut ranked: Vec<Ranked<'_>> = Vec::with_capacity(shortlist.len());
            for (row_idx, &tpl) in shortlist.iter().enumerate() {
                let mut best = bests[row_idx];
                for &col in &needed[row_idx] {
                    let s = alt_scores[row_idx * m2 + col];
                    if s > best.0 {
                        let (img, ox, oy) = alt_patches[col];
                        best = (s, img, (ox, oy));
                    }
                }
                ranked.push((tpl, best.0, best.1, best.2));
            }
            self.decide_ranked(ranked, 0)
        };

        let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        if b_count <= 2 || threads <= 1 {
            (0..b_count).map(solve_one).collect()
        } else {
            let chunk_size = b_count.div_ceil(threads).max(1);
            let indices: Vec<usize> = (0..b_count).collect();
            std::thread::scope(|scope| {
                let workers: Vec<_> = indices
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let solve = &solve_one;
                        scope.spawn(move || chunk.iter().map(|&b| solve(b)).collect::<Vec<_>>())
                    })
                    .collect();
                workers
                    .into_iter()
                    .flat_map(|w| w.join().expect("fine GEMM worker panicked"))
                    .collect()
            })
        }
    }

    /// Scalar path for cards whose top rows are hidden by a remaining-time badge (`from > 0`).
    fn identify_look_scalar(&self, look: &Look, candidates: &[usize]) -> Result<usize, Vec<usize>> {
        let Look {
            coarse,
            fine: samples,
            coarse_from,
            from,
        } = look;
        let (coarse_from, from) = (*coarse_from, *from);
        let shortlist: Vec<(usize, f32)> = candidates
            .iter()
            .map(|&i| (i, self.coarse[i].score(coarse, 0, 0, coarse_from)))
            .collect();
        let (unscored, mut shortlist): (Vec<_>, Vec<_>) =
            shortlist.into_iter().partition(|s| s.1 <= -1.0);
        shortlist.sort_by(|a, b| b.1.total_cmp(&a.1));
        shortlist.truncate(SHORTLIST);
        shortlist.extend(unscored);

        let ranked: Vec<Ranked<'_>> = shortlist
            .into_iter()
            .map(|(i, _)| {
                let t = &self.fine[i];
                debug_assert_eq!(
                    t.width + 2 * SEARCH,
                    samples[1].width(),
                    "the measured-size sample spans the template and the search margin"
                );
                let mut best = (f32::MIN, &samples[1], (0, 0));
                for oy in 0..=2 * SEARCH {
                    for ox in 0..=2 * SEARCH {
                        let score = t.score(&samples[1], ox, oy, from);
                        if score > best.0 {
                            best = (score, &samples[1], (ox, oy));
                        }
                    }
                }
                let (bx, by) = best.2;
                for fine in [&samples[0], &samples[2]] {
                    for oy in by.saturating_sub(1)..=(by + 1).min(2 * SEARCH) {
                        for ox in bx.saturating_sub(1)..=(bx + 1).min(2 * SEARCH) {
                            let score = t.score(fine, ox, oy, from);
                            if score > best.0 {
                                best = (score, fine, (ox, oy));
                            }
                        }
                    }
                }
                (i, best.0, best.1, best.2)
            })
            .collect();
        self.decide_ranked(ranked, from)
    }

    /// Final acceptance/rejection decision from fine-scored candidates.
    fn decide_ranked(&self, mut ranked: Vec<Ranked<'_>>, from: u32) -> Result<usize, Vec<usize>> {
        // Icons as bright as the card's (NCC and tint ignore brightness).
        ranked
            .retain(|&(i, _, fine, (ox, oy))| self.fine[i].level(fine, ox, oy, from) <= MAX_LEVEL);
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

        let Some(&(best, score, fine, (ox, oy))) = ranked.first() else {
            return Err(Vec::new());
        };
        // A recoloured twin (a green ticket for a blue one) matches in shape only.
        if self.fine[best].tint(fine, ox, oy, from) > MAX_TINT {
            return Err(Vec::new());
        }
        // The icons the card could be when no single one stands out.
        let tied = || -> Vec<usize> {
            ranked
                .iter()
                .take_while(|r| r.1 >= CLEAR.0 && score - r.1 < CLOSE.1)
                .map(|r| r.0)
                .collect()
        };
        let Some(&(runner_up, next, _, _)) = ranked.get(1) else {
            return self.alone(&ranked, from);
        };
        let lead = score - next;
        if score >= CLEAR.0 && lead >= needed_lead(score) {
            return Ok(best);
        }
        if score < DETAIL.0 || lead >= CLOSE.1 {
            return Err(tied());
        }
        if let Some(found) = self.by_background(&ranked, from) {
            return Ok(found);
        }
        // Compare both icons where they differ, at the winner's position.
        let (first_tpl, second_tpl) = (&self.fine[best], &self.fine[runner_up]);
        let tpl_width = first_tpl.width as usize;
        let differing: Vec<(Rgb, Rgb, [u8; 3])> = first_tpl
            .rgba
            .iter()
            .enumerate()
            .skip((from * first_tpl.width) as usize)
            .filter_map(|(idx, &pt)| {
                if (pt & 0xFF00_0000) == 0 {
                    return None;
                }
                let (x, y) = ((idx % tpl_width) as u32, (idx / tpl_width) as u32);
                let ta = [
                    f32::from((pt & 0xFF) as u8),
                    f32::from(((pt >> 8) & 0xFF) as u8),
                    f32::from(((pt >> 16) & 0xFF) as u8),
                ];
                let tb = second_tpl.at(x, y)?;
                let diff: f32 = (0..3).map(|c| (ta[c] - tb[c]).abs()).sum();
                (diff >= DIFFERENT).then(|| (ta, tb, fine.get_pixel(ox + x, oy + y).0))
            })
            .collect();
        let score_a = ncc(differing.iter().map(|&(ta, _, p)| (ta, p)));
        let score_b = ncc(differing.iter().map(|&(_, tb, p)| (tb, p)));
        if score_a >= DETAIL.1 && score_a - score_b >= DETAIL.2 {
            Ok(best)
        } else {
            Err(tied())
        }
    }

    /// The only candidate left (`ranked`'s first): taken from `CLEAR.0`, or
    /// down to `SOLE` on a card of its rarity.
    fn alone(&self, ranked: &[Ranked<'_>], from: u32) -> Result<usize, Vec<usize>> {
        let &(best, score, fine, (ox, oy)) = &ranked[0];
        let on_its_card = || {
            self.rarity[best].is_some()
                && self.fine[best]
                    .background(fine, ox, oy, from)
                    .and_then(Rarity::of_background)
                    == self.rarity[best]
        };
        if score >= CLEAR.0 || (score >= SOLE && on_its_card()) {
            Ok(best)
        } else {
            Err(Vec::new())
        }
    }

    /// Twins drawn alike for two rarities are told by the card behind them,
    /// which has the colour of its rarity; then the drawing tells the kind
    /// among the icons of that rarity (`ranked` best first).
    fn by_background(&self, ranked: &[Ranked<'_>], from: u32) -> Option<usize> {
        let (&(best, _, fine, (ox, oy)), &(runner_up, ..)) = (ranked.first()?, ranked.get(1)?);
        if self.rarity[best] == self.rarity[runner_up] {
            return None;
        }
        let rarity = Rarity::of_background(self.fine[best].background(fine, ox, oy, from)?)?;
        let mut alike = ranked.iter().filter(|r| self.rarity[r.0] == Some(rarity));
        let &(first, score, ..) = alike.next()?;
        let lead = alike.next().map_or(f32::INFINITY, |r| score - r.1);
        (score >= CLEAR.0 && lead >= needed_lead(score)).then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_names_the_rarity_of_its_colour() {
        // Measured on the fixtures (2026-10-13), each rarity's extremes.
        let cases = [
            ([0.313, 0.334, 0.350], Some(Rarity::N)),
            ([0.340, 0.338, 0.322], Some(Rarity::N)),
            ([0.304, 0.334, 0.362], Some(Rarity::R)),
            ([0.297, 0.333, 0.369], Some(Rarity::R)),
            ([0.369, 0.343, 0.288], Some(Rarity::SR)),
            ([0.331, 0.292, 0.377], Some(Rarity::SSR)),
            // Halfway between grey and blue, a background names neither.
            ([0.3105, 0.3345, 0.355], None),
        ];
        for (chroma, rarity) in cases {
            assert_eq!(Rarity::of_background(chroma), rarity, "{chroma:?}");
        }
    }

    #[test]
    fn gpu_and_cpu_backends_agree_on_all_cards() {
        #[cfg(windows)]
        assert!(
            crate::gpu::available(),
            "D3D11 GPU compute backend must be available on Windows"
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let recognizer = crate::Recognizer::load(&root.join("data")).expect("data loads");
        for (fixture, list) in [
            ("tests/fixtures/items-16x9-list-top.png", crate::List::Items),
            (
                "tests/fixtures/equipment-16x9-top.png",
                crate::List::Equipment,
            ),
        ] {
            let image = image::open(root.join(fixture))
                .expect("fixture opens")
                .to_rgb8();
            let cards = crate::grid::find_cards(&image);
            let looks: Vec<Look> = cards
                .iter()
                .map(|c| IconMatcher::look(&image, c, crate::grid::badge_bottom(&image, c)))
                .collect();
            let matcher = recognizer.catalog(list).matcher();
            let candidates: Vec<usize> = (0..matcher.coarse.len()).collect();
            let cpu = matcher.identify_looks_with_backend(&looks, &candidates, Backend::Cpu);
            let gpu = matcher.identify_looks_with_backend(&looks, &candidates, Backend::Gpu);
            assert_eq!(
                gpu, cpu,
                "GPU and CPU icon matching must agree on every card in {fixture}"
            );
            let scalar: Vec<_> = looks
                .iter()
                .map(|l| matcher.identify_look_scalar(l, &candidates))
                .collect();
            assert_eq!(
                cpu, scalar,
                "CPU GEMM and scalar reference must agree on every card in {fixture}"
            );
        }
    }
}
