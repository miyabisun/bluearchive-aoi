//! Tells which SchaleDB icon a card shows.
//!
//! The game draws the whole SchaleDB icon canvas upright, scaled to
//! `ICON_HEIGHT_RATIO` of the card height and centred on the card. Cards are
//! resampled to a fixed size, so templates are prepared once for any window
//! size. Coarse and fine template matching run as batched zero-mean unit-norm
//! matrix multiplications (GPU compute shader when available, with a SIMD/GEMM
//! CPU fallback).
//!
//! Multiple matchers that share the same underlying icons under different masks
//! (such as the item list and shop goods) share a single `IconBank` on both CPU
//! and GPU. Once uploaded to GPU VRAM, the CPU copy of packed fine pixels is
//! released when an on-demand `IconLoader` is available.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicU8, Ordering},
    },
};

use fast_image_resize as fr;
use image::{RgbImage, RgbaImage, imageops::FilterType};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use crate::gpu::{BankUpload, GpuBank, GpuMask, MaskUpload};
use crate::{gpu::Backend, grid::Card};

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
/// Maximum number of on-demand decoded fine template boxes kept in the CPU fallback cache.
const FINE_CACHE_CAP: usize = 64;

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

impl Mask {
    #[inline]
    fn covers(self, x: u32, y: u32, width: u32, height: u32) -> bool {
        x as f32 >= self.left * width as f32 && y as f32 >= self.top * height as f32
    }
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
/// Most difference in average tint for a match.
const MAX_TINT: f32 = 0.04;
/// Most difference in average brightness for a candidate.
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

    /// SHA-256 digest of everything `bytes()` encodes plus `missing`, without allocating.
    pub(crate) fn digest(&self, missing: Option<usize>) -> [u8; 32] {
        use sha2::{Digest as _, Sha256};
        let mut hasher = Sha256::new();
        for picture in std::iter::once(&self.coarse).chain(&self.fine) {
            hasher.update(picture.width().to_le_bytes());
            hasher.update(picture.height().to_le_bytes());
            hasher.update(picture.as_raw());
        }
        hasher.update(self.coarse_from.to_le_bytes());
        hasher.update(self.from.to_le_bytes());
        hasher.update(missing.map_or(u64::MAX, |m| m as u64).to_le_bytes());
        hasher.finalize().into()
    }
}

/// How far from the icon's drawing a pixel of the card behind it is taken, in
/// template pixels (the drawing's edge blurs, and the match may be a pixel off).
const BACKGROUND_ROOM: i64 = 2;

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
const FINE_MASK_WORDS_U64: usize = FINE_PIXELS.div_ceil(64);

#[inline]
const fn mask_bit(mask_idx: usize) -> u32 {
    1u32 << (24 + mask_idx)
}

/// Tight bounding box of one fine template inside `[0..FINE_W, 0..FINE_HEIGHT]`.
#[derive(Clone, Copy)]
struct FineBoxMeta {
    offset: usize,
    x0: u32,
    y0: u32,
    bw: u32,
    bh: u32,
}

impl FineBoxMeta {
    #[inline]
    fn from_raw(raw: [u32; 4]) -> Self {
        Self {
            offset: raw[0] as usize,
            x0: raw[1] & 0xFFFF,
            y0: raw[1] >> 16,
            bw: raw[2] & 0xFFFF,
            bh: raw[2] >> 16,
        }
    }

    #[inline]
    fn len(self) -> usize {
        (self.bw * self.bh) as usize
    }
}

/// On-demand decoded fine bounding-box pixels for one icon.
#[derive(Default)]
struct FineBoxCache {
    entries: HashMap<usize, Arc<Vec<u32>>>,
    order: VecDeque<usize>,
}

impl FineBoxCache {
    fn get(&self, idx: usize) -> Option<Arc<Vec<u32>>> {
        self.entries.get(&idx).cloned()
    }

    fn insert(&mut self, idx: usize, pixels: Arc<Vec<u32>>) {
        if self.entries.insert(idx, pixels).is_none() {
            self.order.push_back(idx);
            if self.order.len() > FINE_CACHE_CAP
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
        }
    }

    fn heap_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|v| v.capacity() * size_of::<u32>())
            .sum::<usize>()
            + self.entries.capacity() * (size_of::<usize>() + size_of::<Arc<Vec<u32>>>())
            + self.order.capacity() * size_of::<usize>()
    }
}

/// Lazily built CPU SGEMM matrices for coarse NCC (only allocated if `Backend::Cpu` runs).
struct CpuCoarse {
    t_hat: Vec<f32>,
    mask_px: Vec<f32>,
}

impl CpuCoarse {
    fn build(
        num_templates: usize,
        coarse_rgba: &[u32],
        coarse_meta: &[[f32; 4]],
        bit: u32,
    ) -> Self {
        let mut t_hat = vec![0.0f32; num_templates * COARSE_DIMS];
        let mut mask_px = vec![0.0f32; num_templates * COARSE_PIXELS];
        for ti in 0..num_templates {
            let [mean_t, inv_std_t, _, valid] = coarse_meta[ti];
            if valid < 0.5 {
                continue;
            }
            let src = &coarse_rgba[ti * COARSE_PIXELS..(ti + 1) * COARSE_PIXELS];
            let hat_row = &mut t_hat[ti * COARSE_DIMS..(ti + 1) * COARSE_DIMS];
            let mask_row = &mut mask_px[ti * COARSE_PIXELS..(ti + 1) * COARSE_PIXELS];
            for (p, &pt) in src.iter().enumerate() {
                if (pt & bit) != 0 {
                    let r = f32::from((pt & 0xFF) as u8);
                    let g = f32::from(((pt >> 8) & 0xFF) as u8);
                    let b = f32::from(((pt >> 16) & 0xFF) as u8);
                    hat_row[p * 3] = (r - mean_t) * inv_std_t;
                    hat_row[p * 3 + 1] = (g - mean_t) * inv_std_t;
                    hat_row[p * 3 + 2] = (b - mean_t) * inv_std_t;
                    mask_row[p] = 1.0;
                }
            }
        }
        Self { t_hat, mask_px }
    }

    fn heap_bytes(&self) -> usize {
        self.t_hat.capacity() * size_of::<f32>() + self.mask_px.capacity() * size_of::<f32>()
    }
}

/// Compact per-mask metadata and bitmasks stored inside `IconBank`.
struct MaskData {
    coarse_mask_bits: Vec<u32>,
    coarse_meta: Vec<[f32; 4]>,
    fine_meta: Vec<[f32; 4]>,
    fine_tpl_rgb_sum: Vec<[f32; 3]>,
    fine_tpl_total: Vec<f32>,
    fine_tpl_count: Vec<f32>,
    fine_opaque_bits: Vec<u64>,
    fine_clear_bits: Vec<u64>,
    cpu_coarse: OnceLock<CpuCoarse>,
}

impl MaskData {
    fn heap_bytes(&self) -> usize {
        self.coarse_mask_bits.capacity() * size_of::<u32>()
            + self.coarse_meta.capacity() * size_of::<[f32; 4]>()
            + self.fine_meta.capacity() * size_of::<[f32; 4]>()
            + self.fine_tpl_rgb_sum.capacity() * size_of::<[f32; 3]>()
            + self.fine_tpl_total.capacity() * size_of::<f32>()
            + self.fine_tpl_count.capacity() * size_of::<f32>()
            + self.fine_opaque_bits.capacity() * size_of::<u64>()
            + self.fine_clear_bits.capacity() * size_of::<u64>()
            + self.cpu_coarse.get().map_or(0, CpuCoarse::heap_bytes)
    }
}

/// On-demand icon decoder callback for releasing CPU fine pixels after GPU upload.
pub(crate) type IconLoader = Arc<dyn Fn(usize) -> Result<RgbaImage, String> + Send + Sync>;

/// Per-icon output built by one worker before flattening into `IconBank`.
struct BuiltIcon {
    coarse_rgba: [u32; COARSE_PIXELS],
    fine_x0: u32,
    fine_y0: u32,
    fine_bw: u32,
    fine_bh: u32,
    fine_box: Vec<u32>,
    masks: Vec<BuiltMaskIcon>,
}

struct BuiltMaskIcon {
    coarse_mask_bits: [u32; COARSE_MASK_WORDS],
    coarse_meta: [f32; 4],
    fine_meta: [f32; 4],
    fine_tpl_rgb_sum: [f32; 3],
    fine_tpl_total: f32,
    fine_tpl_count: f32,
    fine_opaque_bits: [u64; FINE_MASK_WORDS_U64],
    fine_clear_bits: [u64; FINE_MASK_WORDS_U64],
}

fn compute_stats(rgba: &[u32], bit: u32) -> [f32; 4] {
    let (mut n, mut st, mut stt) = (0.0f64, 0.0f64, 0.0f64);
    for &p in rgba {
        if (p & bit) != 0 {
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

fn build_mask_icon(
    coarse_rgba: &[u32; COARSE_PIXELS],
    fine_full: &[u32],
    fine_img: &RgbaImage,
    mask: Mask,
    bit: u32,
) -> BuiltMaskIcon {
    let coarse_meta = compute_stats(coarse_rgba, bit);
    let mut coarse_mask_bits = [0u32; COARSE_MASK_WORDS];
    if coarse_meta[3] > 0.5 {
        for (p, &pt) in coarse_rgba.iter().enumerate() {
            if (pt & bit) != 0 {
                coarse_mask_bits[p / 32] |= 1u32 << (p % 32);
            }
        }
    }

    let fine_meta = compute_stats(fine_full, bit);
    let mut fine_tpl_rgb_sum = [0.0f32; 3];
    let mut fine_tpl_total = 0.0f32;
    let mut fine_tpl_count = 0.0f32;
    let mut fine_opaque_bits = [0u64; FINE_MASK_WORDS_U64];
    for (p, &pt) in fine_full.iter().enumerate() {
        if (pt & bit) != 0 {
            let r = f32::from((pt & 0xFF) as u8);
            let g = f32::from(((pt >> 8) & 0xFF) as u8);
            let b = f32::from(((pt >> 16) & 0xFF) as u8);
            fine_tpl_rgb_sum[0] += r;
            fine_tpl_rgb_sum[1] += g;
            fine_tpl_rgb_sum[2] += b;
            fine_tpl_total += r + g + b;
            fine_tpl_count += 3.0;
            fine_opaque_bits[p / 64] |= 1u64 << (p % 64);
        }
    }

    let room = -BACKGROUND_ROOM..=BACKGROUND_ROOM;
    let bare = |x: i64, y: i64| {
        let inside =
            (0..i64::from(FINE_W)).contains(&x) && (0..i64::from(FINE_HEIGHT)).contains(&y);
        inside && {
            let (x, y) = (x as u32, y as u32);
            fine_img.get_pixel(x, y).0[3] == 0 && !mask.covers(x, y, FINE_W, FINE_HEIGHT)
        }
    };
    let mut fine_clear_bits = [0u64; FINE_MASK_WORDS_U64];
    for (p, (x, y, _)) in fine_img.enumerate_pixels().enumerate() {
        let (x, y) = (i64::from(x), i64::from(y));
        if room
            .clone()
            .all(|dy| room.clone().all(|dx| bare(x + dx, y + dy)))
        {
            fine_clear_bits[p / 64] |= 1u64 << (p % 64);
        }
    }

    BuiltMaskIcon {
        coarse_mask_bits,
        coarse_meta,
        fine_meta,
        fine_tpl_rgb_sum,
        fine_tpl_total,
        fine_tpl_count,
        fine_opaque_bits,
        fine_clear_bits,
    }
}

fn build_one_icon(icon: &RgbaImage, masks: &[Mask]) -> BuiltIcon {
    let coarse_img = image::imageops::resize(icon, COARSE_W, COARSE_HEIGHT, FilterType::Triangle);
    let mut coarse_rgba = [0u32; COARSE_PIXELS];
    for (p, (x, y, px)) in coarse_img.enumerate_pixels().enumerate() {
        if px.0[3] >= OPAQUE {
            let mut flags = 0u32;
            for (mi, &mask) in masks.iter().enumerate() {
                if !mask.covers(x, y, COARSE_W, COARSE_HEIGHT) {
                    flags |= mask_bit(mi);
                }
            }
            if flags != 0 {
                coarse_rgba[p] = u32::from(px.0[0])
                    | (u32::from(px.0[1]) << 8)
                    | (u32::from(px.0[2]) << 16)
                    | flags;
            }
        }
    }

    let fine_img = image::imageops::resize(icon, FINE_W, FINE_HEIGHT, FilterType::Triangle);
    let mut fine_full = vec![0u32; FINE_PIXELS];
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (FINE_W, FINE_HEIGHT, 0u32, 0u32);
    let mut any_opaque = false;
    for (p, (x, y, px)) in fine_img.enumerate_pixels().enumerate() {
        if px.0[3] >= OPAQUE {
            let mut flags = 0u32;
            for (mi, &mask) in masks.iter().enumerate() {
                if !mask.covers(x, y, FINE_W, FINE_HEIGHT) {
                    flags |= mask_bit(mi);
                }
            }
            if flags != 0 {
                fine_full[p] = u32::from(px.0[0])
                    | (u32::from(px.0[1]) << 8)
                    | (u32::from(px.0[2]) << 16)
                    | flags;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                any_opaque = true;
            }
        }
    }

    let (left, top, box_w, box_h, fine_box) = if any_opaque {
        let bw = max_x - min_x + 1;
        let bh = max_y - min_y + 1;
        let mut packed = Vec::with_capacity((bw * bh) as usize);
        for ly in 0..bh {
            let row_start = ((min_y + ly) * FINE_W + min_x) as usize;
            packed.extend_from_slice(&fine_full[row_start..row_start + bw as usize]);
        }
        (min_x, min_y, bw, bh, packed)
    } else {
        (0, 0, 0, 0, Vec::new())
    };

    let built_masks = masks
        .iter()
        .enumerate()
        .map(|(mi, &mask)| build_mask_icon(&coarse_rgba, &fine_full, &fine_img, mask, mask_bit(mi)))
        .collect();

    BuiltIcon {
        coarse_rgba,
        fine_x0: left,
        fine_y0: top,
        fine_bw: box_w,
        fine_bh: box_h,
        fine_box,
        masks: built_masks,
    }
}

/// Rebuilds ONLY the tight bounding-box fine pixels for one icon from its source image.
fn rebuild_fine_box(icon: &RgbaImage, masks: &[Mask], meta: FineBoxMeta) -> Vec<u32> {
    if meta.bw == 0 || meta.bh == 0 {
        return Vec::new();
    }
    let fine_img = image::imageops::resize(icon, FINE_W, FINE_HEIGHT, FilterType::Triangle);
    let mut packed = Vec::with_capacity(meta.len());
    for ly in 0..meta.bh {
        let y = meta.y0 + ly;
        for lx in 0..meta.bw {
            let x = meta.x0 + lx;
            let px = fine_img.get_pixel(x, y);
            if px.0[3] >= OPAQUE {
                let mut flags = 0u32;
                for (mi, &mask) in masks.iter().enumerate() {
                    if !mask.covers(x, y, FINE_W, FINE_HEIGHT) {
                        flags |= mask_bit(mi);
                    }
                }
                if flags != 0 {
                    packed.push(
                        u32::from(px.0[0])
                            | (u32::from(px.0[1]) << 8)
                            | (u32::from(px.0[2]) << 16)
                            | flags,
                    );
                    continue;
                }
            }
            packed.push(0);
        }
    }
    packed
}

/// Shared template store supporting 1 or more masks over a common icon set.
pub(crate) struct IconBank {
    masks: Vec<Mask>,
    num_icons: usize,
    coarse_rgba: Vec<u32>,
    fine_bounds: Vec<[u32; 4]>,
    fine_pixels: RwLock<Option<Vec<u32>>>,
    per_mask: Vec<MaskData>,
    loader: Option<IconLoader>,
    fine_cache: Mutex<FineBoxCache>,
    #[cfg(windows)]
    gpu: OnceLock<Option<GpuBank>>,
}

impl IconBank {
    /// Builds a bank in parallel by streaming one decoded icon per worker thread so peak
    /// temporary heap stays bounded to `O(num_threads)` images.
    pub(crate) fn build_streaming(
        count: usize,
        masks: &[Mask],
        loader: IconLoader,
    ) -> Result<Arc<Self>, String> {
        let built = build_icons_parallel(count, masks, |i| loader(i))?;
        Ok(Arc::new(Self::from_built(masks, built, Some(loader))))
    }

    /// Builds a bank directly from in-memory icons (retains `fine_pixels` on CPU since no
    /// reloader is available).
    fn from_images(icons: &[RgbaImage], masks: &[Mask]) -> Arc<Self> {
        let built = build_icons_parallel(icons.len(), masks, |i| Ok(icons[i].clone()))
            .expect("in-memory icon build cannot fail");
        Arc::new(Self::from_built(masks, built, None))
    }

    fn from_built(masks: &[Mask], built: Vec<BuiltIcon>, loader: Option<IconLoader>) -> Self {
        let num_icons = built.len();
        let num_masks = masks.len();
        let mut coarse_rgba = Vec::with_capacity(num_icons * COARSE_PIXELS);
        let mut fine_bounds = Vec::with_capacity(num_icons);
        let total_fine: usize = built.iter().map(|b| b.fine_box.len()).sum();
        let mut fine_pixels = Vec::with_capacity(total_fine);
        let mut per_mask: Vec<MaskData> = (0..num_masks)
            .map(|_| MaskData {
                coarse_mask_bits: Vec::with_capacity(num_icons * COARSE_MASK_WORDS),
                coarse_meta: Vec::with_capacity(num_icons),
                fine_meta: Vec::with_capacity(num_icons),
                fine_tpl_rgb_sum: Vec::with_capacity(num_icons),
                fine_tpl_total: Vec::with_capacity(num_icons),
                fine_tpl_count: Vec::with_capacity(num_icons),
                fine_opaque_bits: Vec::with_capacity(num_icons * FINE_MASK_WORDS_U64),
                fine_clear_bits: Vec::with_capacity(num_icons * FINE_MASK_WORDS_U64),
                cpu_coarse: OnceLock::new(),
            })
            .collect();

        for icon in built {
            coarse_rgba.extend_from_slice(&icon.coarse_rgba);
            let offset = fine_pixels.len() as u32;
            let len = icon.fine_box.len() as u32;
            fine_bounds.push([
                offset,
                icon.fine_x0 | (icon.fine_y0 << 16),
                icon.fine_bw | (icon.fine_bh << 16),
                len,
            ]);
            fine_pixels.extend_from_slice(&icon.fine_box);
            for (mi, m) in icon.masks.into_iter().enumerate() {
                let dst = &mut per_mask[mi];
                dst.coarse_mask_bits.extend_from_slice(&m.coarse_mask_bits);
                dst.coarse_meta.push(m.coarse_meta);
                dst.fine_meta.push(m.fine_meta);
                dst.fine_tpl_rgb_sum.push(m.fine_tpl_rgb_sum);
                dst.fine_tpl_total.push(m.fine_tpl_total);
                dst.fine_tpl_count.push(m.fine_tpl_count);
                dst.fine_opaque_bits.extend_from_slice(&m.fine_opaque_bits);
                dst.fine_clear_bits.extend_from_slice(&m.fine_clear_bits);
            }
        }

        Self {
            masks: masks.to_vec(),
            num_icons,
            coarse_rgba,
            fine_bounds,
            fine_pixels: RwLock::new(Some(fine_pixels)),
            per_mask,
            loader,
            fine_cache: Mutex::new(FineBoxCache::default()),
            #[cfg(windows)]
            gpu: OnceLock::new(),
        }
    }

    /// Uploads shared `coarse_rgba`, `fine_bounds`, and tight-bbox `fine_pixels` to GPU VRAM once,
    /// then drops the CPU `fine_pixels` copy if an on-demand `IconLoader` is attached.
    #[cfg(windows)]
    fn gpu_bank(&self) -> Option<&GpuBank> {
        self.gpu
            .get_or_init(|| {
                let guard = self
                    .fine_pixels
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                let uploaded = guard.as_ref().and_then(|fine_rgba| {
                    GpuBank::upload(&BankUpload {
                        num_templates: self.num_icons,
                        coarse_pixels: COARSE_PIXELS,
                        coarse_rgba: &self.coarse_rgba,
                        fine_bounds: &self.fine_bounds,
                        fine_rgba,
                    })
                });
                drop(guard);
                if uploaded.is_some() && self.loader.is_some() {
                    let mut write = self
                        .fine_pixels
                        .write()
                        .unwrap_or_else(PoisonError::into_inner);
                    *write = None;
                }
                uploaded
            })
            .as_ref()
    }

    /// Fetches the tight-bbox packed fine pixels for template `idx`, reading from CPU memory if
    /// resident or reconstructing on demand into the bounded fallback cache if released to GPU.
    fn fine_box_pixels(&self, idx: usize) -> Option<(FineBoxMeta, Arc<Vec<u32>>)> {
        let meta = FineBoxMeta::from_raw(self.fine_bounds[idx]);
        {
            let guard = self
                .fine_pixels
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(all) = guard.as_ref() {
                return Some((
                    meta,
                    Arc::new(all[meta.offset..meta.offset + meta.len()].to_vec()),
                ));
            }
        }
        {
            let cache = self
                .fine_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = cache.get(idx) {
                return Some((meta, hit));
            }
        }
        let loader = self.loader.as_ref()?;
        let image = loader(idx).ok()?;
        let pixels = Arc::new(rebuild_fine_box(&image, &self.masks, meta));
        let mut cache = self
            .fine_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.insert(idx, Arc::clone(&pixels));
        Some((meta, pixels))
    }

    /// Approximate CPU heap bytes currently occupied by this shared bank.
    pub(crate) fn heap_bytes(&self) -> usize {
        let fine_bytes = self
            .fine_pixels
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(0, |v| v.capacity() * size_of::<u32>());
        let cache_bytes = self
            .fine_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .heap_bytes();
        let masks_bytes: usize = self.per_mask.iter().map(MaskData::heap_bytes).sum();
        self.masks.capacity() * size_of::<Mask>()
            + self.coarse_rgba.capacity() * size_of::<u32>()
            + self.fine_bounds.capacity() * size_of::<[u32; 4]>()
            + fine_bytes
            + cache_bytes
            + masks_bytes
    }
}

fn build_icons_parallel(
    count: usize,
    masks: &[Mask],
    load: impl Fn(usize) -> Result<RgbaImage, String> + Sync,
) -> Result<Vec<BuiltIcon>, String> {
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    if count <= 8 || threads <= 1 {
        return (0..count)
            .map(|i| Ok(build_one_icon(&load(i)?, masks)))
            .collect();
    }
    let chunk_size = count.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..count)
            .step_by(chunk_size)
            .map(|start| {
                let end = (start + chunk_size).min(count);
                let load = &load;
                scope.spawn(move || {
                    (start..end)
                        .map(|i| Ok(build_one_icon(&load(i)?, masks)))
                        .collect::<Result<Vec<_>, String>>()
                })
            })
            .collect();
        let mut out = Vec::with_capacity(count);
        for h in handles {
            out.extend(h.join().expect("template builder worker panicked")?);
        }
        Ok(out)
    })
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

/// Packs an `RgbImage` into `u32` RGBA8 (`R | G<<8 | B<<16`) for GPU upload.
#[cfg(windows)]
fn pack_rgb_u32(image: &RgbImage, out: &mut Vec<u32>) {
    for &[r, g, b] in image.as_raw().as_chunks::<3>().0 {
        out.push(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16));
    }
}

/// Evaluates `Template::score` on a packed coarse slice (`COARSE_W x COARSE_HEIGHT`).
fn score_coarse_scalar(rgba: &[u32], bit: u32, image: &RgbImage, from: u32) -> f32 {
    let (mut n, mut st, mut si, mut stt, mut sii, mut sti) =
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let w = COARSE_W as usize;
    for (i, &pt) in rgba.iter().enumerate().skip((from * COARSE_W) as usize) {
        if (pt & bit) != 0 {
            let (x, y) = (i % w, i / w);
            let off = y * stride + x * 3;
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

/// Evaluates `Template::score` on a tight-bbox packed fine slice.
fn score_fine_box_scalar(
    meta: FineBoxMeta,
    pixels: &[u32],
    bit: u32,
    image: &RgbImage,
    ox: u32,
    oy: u32,
    from: u32,
) -> f32 {
    let (mut n, mut st, mut si, mut stt, mut sii, mut sti) =
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let raw = image.as_raw();
    let stride = image.width() as usize * 3;
    let bw = meta.bw as usize;
    let start_ly = from.saturating_sub(meta.y0);
    if start_ly >= meta.bh {
        return -1.0;
    }
    for ly in start_ly..meta.bh {
        let y = (oy + meta.y0 + ly) as usize;
        let row = &pixels[(ly as usize) * bw..(ly as usize + 1) * bw];
        for (lx, &pt) in row.iter().enumerate() {
            if (pt & bit) != 0 {
                let off = y * stride + (ox as usize + meta.x0 as usize + lx) * 3;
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
    }
    let var_t = stt - st * st / n;
    let var_i = sii - si * si / n;
    if n < 30.0 || var_t <= 0.0 || var_i <= 0.0 {
        return -1.0;
    }
    (sti - st * si / n) / (var_t * var_i).sqrt()
}

/// Runs CPU batched coarse NCC via `matrixmultiply::sgemm`.
fn cpu_coarse_scores(
    t_count: usize,
    cpu: &CpuCoarse,
    coarse_meta: &[[f32; 4]],
    looks: &[&Look],
) -> Vec<f32> {
    let b_count = looks.len();
    if t_count == 0 || b_count == 0 {
        return Vec::new();
    }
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
            cpu.t_hat.as_ptr(),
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
            cpu.mask_px.as_ptr(),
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
    let mut out = vec![-1.0f32; b_count * t_count];
    for t in 0..t_count {
        let [_, _, inv_n, valid] = coarse_meta[t];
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

fn pack_fine_templates(
    bank: &IconBank,
    bit: u32,
    fine_meta: &[[f32; 4]],
    shortlist: &[usize],
) -> (Vec<f32>, Vec<f32>) {
    let rows = shortlist.len();
    let mut t_hat = vec![0.0f32; rows * FINE_DIMS];
    let mut m_px = vec![0.0f32; rows * FINE_PIXELS];
    let resident_guard = bank
        .fine_pixels
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let fw = FINE_W as usize;
    for (row_idx, &ti) in shortlist.iter().enumerate() {
        let [mean_t, inv_std_t, _, valid] = fine_meta[ti];
        if valid < 0.5 {
            continue;
        }
        let hat = &mut t_hat[row_idx * FINE_DIMS..(row_idx + 1) * FINE_DIMS];
        let mask = &mut m_px[row_idx * FINE_PIXELS..(row_idx + 1) * FINE_PIXELS];
        let mut fill = |meta: FineBoxMeta, box_px: &[u32]| {
            let bw = meta.bw as usize;
            for ly in 0..meta.bh as usize {
                let py = meta.y0 as usize + ly;
                let row = &box_px[ly * bw..(ly + 1) * bw];
                for (lx, &pt) in row.iter().enumerate() {
                    if (pt & bit) != 0 {
                        let px_i = py * fw + meta.x0 as usize + lx;
                        hat[px_i * 3] = (f32::from((pt & 0xFF) as u8) - mean_t) * inv_std_t;
                        hat[px_i * 3 + 1] =
                            (f32::from(((pt >> 8) & 0xFF) as u8) - mean_t) * inv_std_t;
                        hat[px_i * 3 + 2] =
                            (f32::from(((pt >> 16) & 0xFF) as u8) - mean_t) * inv_std_t;
                        mask[px_i] = 1.0;
                    }
                }
            }
        };
        if let Some(all) = resident_guard.as_ref() {
            let meta = FineBoxMeta::from_raw(bank.fine_bounds[ti]);
            fill(meta, &all[meta.offset..meta.offset + meta.len()]);
        } else if let Some((meta, box_px)) = bank.fine_box_pixels(ti) {
            fill(meta, &box_px);
        }
    }
    (t_hat, m_px)
}

/// Evaluates fine NCC for one card's shortlisted templates over `patches` (`(sample_ref, ox, oy)`)
/// using L2-resident pre-normalized matrices and `matrixmultiply::sgemm`.
fn cpu_fine_gemm(
    bank: &IconBank,
    bit: u32,
    fine_meta: &[[f32; 4]],
    shortlist: &[usize],
    patches: &[(&RgbImage, u32, u32)],
) -> Vec<f32> {
    let rows = shortlist.len();
    let cols = patches.len();
    if rows == 0 || cols == 0 {
        return Vec::new();
    }
    let (t_hat, m_px) = pack_fine_templates(bank, bit, fine_meta, shortlist);
    let fw = FINE_W as usize;

    let mut x_rgb = vec![0.0f32; FINE_DIMS * cols];
    let mut x_stats = vec![0.0f32; FINE_PIXELS * 2 * cols];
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

pub struct IconMatcher {
    bank: Arc<IconBank>,
    mask_idx: usize,
    len: usize,
    /// The rarity of each icon's items, where they agree.
    rarity: Vec<Option<Rarity>>,
    #[cfg(windows)]
    gpu_mask: OnceLock<Option<GpuMask>>,
}

impl IconMatcher {
    /// Templates of `icons` and their `rarity`, leaving out the canvas part
    /// under `mask`.
    pub fn new(icons: &[RgbaImage], rarity: Vec<Option<Rarity>>, mask: Mask) -> Self {
        let bank = IconBank::from_images(icons, &[mask]);
        Self::from_shared(bank, 0, icons.len(), rarity)
    }

    /// Creates a matcher viewing the first `len` icons of a shared `IconBank` under `mask_idx`.
    pub(crate) fn from_shared(
        bank: Arc<IconBank>,
        mask_idx: usize,
        len: usize,
        rarity: Vec<Option<Rarity>>,
    ) -> Self {
        debug_assert!(len <= bank.num_icons, "matcher length within shared bank");
        debug_assert!(mask_idx < bank.masks.len(), "mask index within shared bank");
        Self {
            bank,
            mask_idx,
            len,
            rarity,
            #[cfg(windows)]
            gpu_mask: OnceLock::new(),
        }
    }

    /// Underlying shared template bank.
    pub(crate) fn bank(&self) -> &Arc<IconBank> {
        &self.bank
    }

    /// Approximate CPU heap bytes owned exclusively by this matcher (excluding shared `IconBank`).
    pub(crate) fn own_heap_bytes(&self) -> usize {
        self.rarity.capacity() * size_of::<Option<Rarity>>()
    }

    #[inline]
    fn mask_data(&self) -> &MaskData {
        &self.bank.per_mask[self.mask_idx]
    }

    #[inline]
    fn bit(&self) -> u32 {
        mask_bit(self.mask_idx)
    }

    /// Pre-uploads coarse and fine templates to GPU memory so the first matched frame pays no
    /// upload latency. Returns `true` if the GPU backend is ready.
    pub fn warm_gpu(&self) -> bool {
        #[cfg(windows)]
        {
            self.gpu_handles().is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(windows)]
    fn gpu_handles(&self) -> Option<(&GpuBank, &GpuMask)> {
        let bank = self.bank.gpu_bank()?;
        let mask = self
            .gpu_mask
            .get_or_init(|| {
                let data = self.mask_data();
                GpuMask::upload(&MaskUpload {
                    num_templates: self.len,
                    mask_bit: self.bit(),
                    mask_words: COARSE_MASK_WORDS,
                    coarse_mask_bits: &data.coarse_mask_bits[..self.len * COARSE_MASK_WORDS],
                    coarse_meta: &data.coarse_meta[..self.len],
                    fine_meta: &data.fine_meta[..self.len],
                })
            })
            .as_ref()?;
        Some((bank, mask))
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
        #[cfg(windows)] backend: Backend,
        #[cfg(not(windows))] _: Backend,
    ) -> Vec<Result<usize, Vec<usize>>> {
        if looks.is_empty() {
            return Vec::new();
        }
        #[cfg(windows)]
        if backend != Backend::Cpu
            && let Some((gpu_bank, gpu_mask)) = self.gpu_handles()
            && let Ok(found) = self.identify_all_gpu(gpu_bank, gpu_mask, looks, candidates)
        {
            return found;
        }
        let mut results: Vec<Option<Result<usize, Vec<usize>>>> = vec![None; looks.len()];
        let mut std_indices = Vec::new();
        let mut std_looks: Vec<&Look> = Vec::new();
        let mut badged_indices = Vec::new();
        let mut badged_looks: Vec<&Look> = Vec::new();
        for (idx, look) in looks.iter().enumerate() {
            if look.coarse_from == 0 && look.from == 0 {
                std_indices.push(idx);
                std_looks.push(look);
            } else {
                badged_indices.push(idx);
                badged_looks.push(look);
            }
        }
        if !badged_indices.is_empty() {
            let badged_results = self.identify_badged_scalar(&badged_looks, candidates);
            for (idx, res) in badged_indices.into_iter().zip(badged_results) {
                results[idx] = Some(res);
            }
        }
        if !std_looks.is_empty() {
            let batch_results = self.identify_batch_cpu(&std_looks, candidates);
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
        let t_count = self.len;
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
    #[cfg(windows)]
    fn gpu_coarse_shortlists(
        &self,
        gpu_bank: &GpuBank,
        gpu_mask: &GpuMask,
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
        let coarse_scores = gpu_bank.score_coarse(gpu_mask, b_count, &x_rgb, &x_px)?;
        Ok(self.shortlists_from_scores(b_count, &coarse_scores, candidates))
    }

    /// Unified GPU path across mixed `from == 0` and badged (`from > 0`) cards, running one
    /// combined 2-pass fine dispatch instead of separate batches.
    #[cfg(windows)]
    fn identify_all_gpu(
        &self,
        gpu_bank: &GpuBank,
        gpu_mask: &GpuMask,
        looks: &[Look],
        candidates: &[usize],
    ) -> Result<Vec<Result<usize, Vec<usize>>>, String> {
        let all_refs: Vec<&Look> = looks.iter().collect();
        let mut std_indices = Vec::with_capacity(looks.len());
        let mut std_looks = Vec::with_capacity(looks.len());
        let mut badged_indices = Vec::new();
        let mut badged_looks = Vec::new();
        for (idx, &look) in all_refs.iter().enumerate() {
            if look.coarse_from == 0 && look.from == 0 {
                std_indices.push(idx);
                std_looks.push(look);
            } else {
                badged_indices.push(idx);
                badged_looks.push(look);
            }
        }
        if badged_looks.is_empty() {
            let shortlists =
                self.gpu_coarse_shortlists(gpu_bank, gpu_mask, &all_refs, candidates)?;
            return self.gpu_fine_and_decide(gpu_bank, gpu_mask, &all_refs, &shortlists);
        }
        if std_looks.is_empty() {
            let shortlists = self.cpu_badged_shortlists(&all_refs, candidates);
            return self.gpu_fine_and_decide(gpu_bank, gpu_mask, &all_refs, &shortlists);
        }
        let std_shortlists =
            self.gpu_coarse_shortlists(gpu_bank, gpu_mask, &std_looks, candidates)?;
        let badged_shortlists = self.cpu_badged_shortlists(&badged_looks, candidates);
        let mut shortlists = vec![Vec::new(); looks.len()];
        for (idx, list) in std_indices.into_iter().zip(std_shortlists) {
            shortlists[idx] = list;
        }
        for (idx, list) in badged_indices.into_iter().zip(badged_shortlists) {
            shortlists[idx] = list;
        }
        self.gpu_fine_and_decide(gpu_bank, gpu_mask, &all_refs, &shortlists)
    }

    /// CPU coarse shortlisting for badged cards (`from > 0`) over the resident `coarse_rgba` buffer.
    #[cfg(windows)]
    fn cpu_badged_shortlists(&self, looks: &[&Look], candidates: &[usize]) -> Vec<Vec<usize>> {
        let bit = self.bit();
        let shortlist_one = |look: &Look| -> Vec<usize> {
            let mut scored = Vec::with_capacity(candidates.len());
            let mut unscored = Vec::new();
            for &i in candidates {
                let slice = &self.bank.coarse_rgba[i * COARSE_PIXELS..(i + 1) * COARSE_PIXELS];
                let s = score_coarse_scalar(slice, bit, &look.coarse, look.coarse_from);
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
        };
        if looks.len() <= 2 {
            looks.iter().map(|l| shortlist_one(l)).collect()
        } else {
            let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
            let chunk = looks.len().div_ceil(threads).max(1);
            std::thread::scope(|scope| {
                let handles: Vec<_> = looks
                    .chunks(chunk)
                    .map(|part| {
                        scope.spawn(move || {
                            part.iter().map(|l| shortlist_one(l)).collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().expect("badged coarse worker panicked"))
                    .collect()
            })
        }
    }

    fn identify_badged_scalar(
        &self,
        looks: &[&Look],
        candidates: &[usize],
    ) -> Vec<Result<usize, Vec<usize>>> {
        if looks.len() <= 2 {
            return looks
                .iter()
                .map(|l| self.identify_look_scalar(l, candidates))
                .collect();
        }
        let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let chunk = looks.len().div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            let handles: Vec<_> = looks
                .chunks(chunk)
                .map(|part| {
                    scope.spawn(move || {
                        part.iter()
                            .map(|l| self.identify_look_scalar(l, candidates))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().expect("badged card worker panicked"))
                .collect()
        })
    }

    /// Runs GPU fine matching (Pass 1 + Pass 2) for `looks` (supporting both `from == 0` and
    /// `from > 0`) and applies the post-ranking decision rules.
    #[cfg(windows)]
    fn gpu_fine_and_decide(
        &self,
        gpu_bank: &GpuBank,
        gpu_mask: &GpuMask,
        looks: &[&Look],
        shortlists: &[Vec<usize>],
    ) -> Result<Vec<Result<usize, Vec<usize>>>, String> {
        let b_count = looks.len();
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
            let from = looks[b].from;
            for &tpl in shortlist {
                for oy in 0..=2 * SEARCH {
                    for ox in 0..=2 * SEARCH {
                        pass1_jobs.push([b as u32, tpl as u32, ox | (oy << 16), from]);
                    }
                }
            }
        }
        let pass1_scores = gpu_bank.score_fine(gpu_mask, (sw, sh), &mid_samples, &pass1_jobs)?;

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
            let from = looks[b].from;
            for &tpl in shortlist {
                let (_, bx, by) = best_mid[pair_idx];
                pair_idx += 1;
                let start = pass2_jobs.len();
                for s_off in 0u32..2 {
                    let sample_idx = (b as u32) * 2 + s_off;
                    for oy in by.saturating_sub(1)..=(by + 1).min(2 * SEARCH) {
                        for ox in bx.saturating_sub(1)..=(bx + 1).min(2 * SEARCH) {
                            pass2_jobs.push([sample_idx, tpl as u32, ox | (oy << 16), from]);
                        }
                    }
                }
                pass2_spans.push((start, pass2_jobs.len()));
            }
        }
        let pass2_scores = gpu_bank.score_fine(gpu_mask, (sw, sh), &alt_samples, &pass2_jobs)?;

        // Assemble final `Ranked` lists and apply identical post-ranking decision rules.
        let mut ranked_per_card: Vec<(Vec<Ranked<'_>>, u32)> = Vec::with_capacity(b_count);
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
                        bx = job[2] & 0xFFFF;
                        by = job[2] >> 16;
                    }
                }
                ranked.push((tpl, best_score, best_sample, (bx, by)));
            }
            ranked_per_card.push((ranked, looks[b].from));
        }
        Ok(self.decide_batch(ranked_per_card))
    }

    #[cfg(windows)]
    fn decide_batch(
        &self,
        ranked_per_card: Vec<(Vec<Ranked<'_>>, u32)>,
    ) -> Vec<Result<usize, Vec<usize>>> {
        let count = ranked_per_card.len();
        let threads = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        if count <= 2 || threads <= 1 {
            ranked_per_card
                .into_iter()
                .map(|(r, from)| self.decide_ranked(r, from))
                .collect()
        } else {
            let chunk = count.div_ceil(threads).max(1);
            std::thread::scope(|scope| {
                let handles: Vec<_> = ranked_per_card
                    .chunks(chunk)
                    .map(|part| {
                        scope.spawn(move || {
                            part.iter()
                                .map(|(r, from)| self.decide_ranked(r.clone(), *from))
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
        let data = self.mask_data();
        let cpu = data.cpu_coarse.get_or_init(|| {
            CpuCoarse::build(
                self.bank.num_icons,
                &self.bank.coarse_rgba,
                &data.coarse_meta,
                self.bit(),
            )
        });
        let coarse_scores = cpu_coarse_scores(self.len, cpu, &data.coarse_meta, looks);
        let shortlists = self.shortlists_from_scores(b_count, &coarse_scores, candidates);
        let bit = self.bit();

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
                cpu_fine_gemm(&self.bank, bit, &data.fine_meta, shortlist, &mid_patches);
            let m1 = mid_patches.len();
            let mut bests: Vec<(f32, &RgbImage, (u32, u32))> = Vec::with_capacity(shortlist.len());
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
                cpu_fine_gemm(&self.bank, bit, &data.fine_meta, shortlist, &alt_patches);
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
        let bit = self.bit();
        let shortlist: Vec<(usize, f32)> = candidates
            .iter()
            .map(|&i| {
                let slice = &self.bank.coarse_rgba[i * COARSE_PIXELS..(i + 1) * COARSE_PIXELS];
                (i, score_coarse_scalar(slice, bit, coarse, coarse_from))
            })
            .collect();
        let (unscored, mut shortlist): (Vec<_>, Vec<_>) =
            shortlist.into_iter().partition(|s| s.1 <= -1.0);
        shortlist.sort_by(|a, b| b.1.total_cmp(&a.1));
        shortlist.truncate(SHORTLIST);
        shortlist.extend(unscored);

        let ranked: Vec<Ranked<'_>> = shortlist
            .into_iter()
            .map(|(i, _)| {
                debug_assert_eq!(
                    FINE_W + 2 * SEARCH,
                    samples[1].width(),
                    "the measured-size sample spans the template and the search margin"
                );
                let Some((meta, pixels)) = self.bank.fine_box_pixels(i) else {
                    return (i, -1.0, &samples[1], (0, 0));
                };
                let mut best = (f32::MIN, &samples[1], (0, 0));
                for oy in 0..=2 * SEARCH {
                    for ox in 0..=2 * SEARCH {
                        let score =
                            score_fine_box_scalar(meta, &pixels, bit, &samples[1], ox, oy, from);
                        if score > best.0 {
                            best = (score, &samples[1], (ox, oy));
                        }
                    }
                }
                let (bx, by) = best.2;
                for fine in [&samples[0], &samples[2]] {
                    for oy in by.saturating_sub(1)..=(by + 1).min(2 * SEARCH) {
                        for ox in bx.saturating_sub(1)..=(bx + 1).min(2 * SEARCH) {
                            let score =
                                score_fine_box_scalar(meta, &pixels, bit, fine, ox, oy, from);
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

    /// How far the average brightness of `image` under template `tpl` is from the icon's own.
    fn fine_level(&self, tpl: usize, image: &RgbImage, ox: u32, oy: u32, from: u32) -> f32 {
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let width = FINE_W as usize;
        if from == 0 {
            let data = self.mask_data();
            let bits =
                &data.fine_opaque_bits[tpl * FINE_MASK_WORDS_U64..(tpl + 1) * FINE_MASK_WORDS_U64];
            let mut img_sum = 0.0f32;
            for (w_idx, &word) in bits.iter().enumerate() {
                let mut bits_word = word;
                let base = w_idx * 64;
                while bits_word != 0 {
                    let bit_idx = bits_word.trailing_zeros() as usize;
                    bits_word &= bits_word - 1;
                    let px_idx = base + bit_idx;
                    let (px, py) = (px_idx % width, px_idx / width);
                    let off = (oy as usize + py) * stride + (ox as usize + px) * 3;
                    img_sum +=
                        f32::from(raw[off]) + f32::from(raw[off + 1]) + f32::from(raw[off + 2]);
                }
            }
            let tpl_sum = data.fine_tpl_total[tpl];
            let count = data.fine_tpl_count[tpl];
            return ((tpl_sum - img_sum) / count.max(1.0) / 255.0).abs();
        }
        let Some((meta, pixels)) = self.bank.fine_box_pixels(tpl) else {
            return f32::INFINITY;
        };
        let bit = self.bit();
        let bw = meta.bw as usize;
        let start_ly = from.saturating_sub(meta.y0);
        let (mut tpl_sum, mut img_sum, mut count) = (0.0f32, 0.0f32, 0.0f32);
        for ly in start_ly..meta.bh {
            let y = (oy + meta.y0 + ly) as usize;
            let row = &pixels[(ly as usize) * bw..(ly as usize + 1) * bw];
            for (lx, &pt) in row.iter().enumerate() {
                if (pt & bit) != 0 {
                    let off = y * stride + (ox as usize + meta.x0 as usize + lx) * 3;
                    tpl_sum += f32::from((pt & 0xFF) as u8)
                        + f32::from(((pt >> 8) & 0xFF) as u8)
                        + f32::from(((pt >> 16) & 0xFF) as u8);
                    img_sum +=
                        f32::from(raw[off]) + f32::from(raw[off + 1]) + f32::from(raw[off + 2]);
                    count += 3.0;
                }
            }
        }
        ((tpl_sum - img_sum) / count.max(1.0) / 255.0).abs()
    }

    /// How far the average hue of `image` under template `tpl` is from the icon's own.
    fn fine_tint(&self, tpl: usize, image: &RgbImage, ox: u32, oy: u32, from: u32) -> f32 {
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let width = FINE_W as usize;
        let share = |v: [f32; 3]| {
            let sum = v.iter().sum::<f32>().max(1.0);
            v.map(|c| c / sum)
        };
        if from == 0 {
            let data = self.mask_data();
            let bits =
                &data.fine_opaque_bits[tpl * FINE_MASK_WORDS_U64..(tpl + 1) * FINE_MASK_WORDS_U64];
            let mut img_sum = [0.0f32; 3];
            for (w_idx, &word) in bits.iter().enumerate() {
                let mut bits_word = word;
                let base = w_idx * 64;
                while bits_word != 0 {
                    let bit_idx = bits_word.trailing_zeros() as usize;
                    bits_word &= bits_word - 1;
                    let px_idx = base + bit_idx;
                    let (px, py) = (px_idx % width, px_idx / width);
                    let off = (oy as usize + py) * stride + (ox as usize + px) * 3;
                    img_sum[0] += f32::from(raw[off]);
                    img_sum[1] += f32::from(raw[off + 1]);
                    img_sum[2] += f32::from(raw[off + 2]);
                }
            }
            let (tpl_share, img_share) = (share(data.fine_tpl_rgb_sum[tpl]), share(img_sum));
            return (0..3).map(|c| (tpl_share[c] - img_share[c]).abs()).sum();
        }
        let Some((meta, pixels)) = self.bank.fine_box_pixels(tpl) else {
            return f32::INFINITY;
        };
        let bit = self.bit();
        let bw = meta.bw as usize;
        let start_ly = from.saturating_sub(meta.y0);
        let (mut tpl_sum, mut img_sum) = ([0.0f32; 3], [0.0f32; 3]);
        for ly in start_ly..meta.bh {
            let y = (oy + meta.y0 + ly) as usize;
            let row = &pixels[(ly as usize) * bw..(ly as usize + 1) * bw];
            for (lx, &pt) in row.iter().enumerate() {
                if (pt & bit) != 0 {
                    let off = y * stride + (ox as usize + meta.x0 as usize + lx) * 3;
                    tpl_sum[0] += f32::from((pt & 0xFF) as u8);
                    tpl_sum[1] += f32::from(((pt >> 8) & 0xFF) as u8);
                    tpl_sum[2] += f32::from(((pt >> 16) & 0xFF) as u8);
                    img_sum[0] += f32::from(raw[off]);
                    img_sum[1] += f32::from(raw[off + 1]);
                    img_sum[2] += f32::from(raw[off + 2]);
                }
            }
        }
        let (tpl_share, img_share) = (share(tpl_sum), share(img_sum));
        (0..3).map(|c| (tpl_share[c] - img_share[c]).abs()).sum()
    }

    /// Chromaticity of the card behind template `tpl` placed at `(ox, oy)`, from row `from` down.
    fn fine_background(
        &self,
        tpl: usize,
        image: &RgbImage,
        ox: u32,
        oy: u32,
        from: u32,
    ) -> Option<Rgb> {
        let data = self.mask_data();
        let bits =
            &data.fine_clear_bits[tpl * FINE_MASK_WORDS_U64..(tpl + 1) * FINE_MASK_WORDS_U64];
        let raw = image.as_raw();
        let stride = image.width() as usize * 3;
        let width = FINE_W as usize;
        let start_px = (from * FINE_W) as usize;
        let start_word = start_px / 64;
        let start_bit = start_px % 64;
        let (mut sum, mut count) = ([0.0f32; 3], 0u32);
        for (w_idx, &word) in bits.iter().enumerate().skip(start_word) {
            let mut bits_word = if w_idx == start_word && start_bit > 0 {
                word & (!0u64 << start_bit)
            } else {
                word
            };
            let base = w_idx * 64;
            while bits_word != 0 {
                let bit_idx = bits_word.trailing_zeros() as usize;
                bits_word &= bits_word - 1;
                let px_idx = base + bit_idx;
                let (px, py) = (px_idx % width, px_idx / width);
                let off = (oy as usize + py) * stride + (ox as usize + px) * 3;
                sum[0] += f32::from(raw[off]);
                sum[1] += f32::from(raw[off + 1]);
                sum[2] += f32::from(raw[off + 2]);
                count += 1;
            }
        }
        let total: f32 = sum.iter().sum();
        (count >= 20 && total > 0.0).then(|| sum.map(|c| c / total))
    }

    /// Final acceptance/rejection decision from fine-scored candidates.
    fn decide_ranked(&self, mut ranked: Vec<Ranked<'_>>, from: u32) -> Result<usize, Vec<usize>> {
        // Sort by NCC score first so brightness (`fine_level`) and on-demand WebP decodes for
        // `from > 0` are evaluated lazily only for candidates that can still affect the outcome.
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

        let mut passed: Vec<Ranked<'_>> = Vec::with_capacity(ranked.len());
        let mut cursor = 0usize;
        while cursor < ranked.len() {
            let cand = ranked[cursor];
            if cand.1 < SOLE {
                return Err(Vec::new());
            }
            cursor += 1;
            if self.fine_level(cand.0, cand.2, cand.3.0, cand.3.1, from) <= MAX_LEVEL {
                passed.push(cand);
                break;
            }
        }
        let Some(&(best, score, fine, (ox, oy))) = passed.first() else {
            return Err(Vec::new());
        };
        // A recoloured twin (a green ticket for a blue one) matches in shape only.
        if self.fine_tint(best, fine, ox, oy, from) > MAX_TINT {
            return Err(Vec::new());
        }
        let clear_need = (score >= CLEAR.0).then(|| needed_lead(score));
        while cursor < ranked.len() {
            let cand = ranked[cursor];
            if clear_need.is_some_and(|need| score - cand.1 >= need) {
                return Ok(best);
            }
            cursor += 1;
            if self.fine_level(cand.0, cand.2, cand.3.0, cand.3.1, from) <= MAX_LEVEL {
                passed.push(cand);
                break;
            }
        }
        let Some(&(runner_up, next, _, _)) = passed.get(1) else {
            return self.alone(&passed, from);
        };
        let lead = score - next;
        if clear_need.is_some_and(|need| lead >= need) {
            return Ok(best);
        }
        // Only when the top two do not clearly separate do we need brightness checks for
        // remaining candidates that can still enter `tied` or affect `by_background`.
        let only_tied = score < DETAIL.0 || lead >= CLOSE.1;
        while cursor < ranked.len() {
            let cand = ranked[cursor];
            if only_tied {
                if cand.1 < CLEAR.0 || score - cand.1 >= CLOSE.1 {
                    break;
                }
            } else if cand.1 <= CLEAR.0 - CLEAR.1 {
                break;
            }
            cursor += 1;
            if self.fine_level(cand.0, cand.2, cand.3.0, cand.3.1, from) <= MAX_LEVEL {
                passed.push(cand);
            }
        }
        // The icons the card could be when no single one stands out.
        let tied = || -> Vec<usize> {
            passed
                .iter()
                .take_while(|r| r.1 >= CLEAR.0 && score - r.1 < CLOSE.1)
                .map(|r| r.0)
                .collect()
        };
        if only_tied {
            return Err(tied());
        }
        if let Some(found) = self.by_background(&passed, from) {
            return Ok(found);
        }
        if self.wins_on_differing_pixels((best, score, fine, (ox, oy)), runner_up, from) {
            Ok(best)
        } else {
            Err(tied())
        }
    }

    /// Compares `best` and `runner_up` exclusively on the pixels where their drawings differ.
    fn wins_on_differing_pixels(&self, best_cand: Ranked<'_>, runner_up: usize, from: u32) -> bool {
        let (best, _, fine, (ox, oy)) = best_cand;
        let (Some((ma, px_a)), Some((mb, px_b))) = (
            self.bank.fine_box_pixels(best),
            self.bank.fine_box_pixels(runner_up),
        ) else {
            return false;
        };
        let bit = self.bit();
        let at_b = |x: u32, y: u32| -> Option<Rgb> {
            if x < mb.x0 || x >= mb.x0 + mb.bw || y < mb.y0 || y >= mb.y0 + mb.bh {
                return None;
            }
            let p = px_b[((y - mb.y0) * mb.bw + (x - mb.x0)) as usize];
            ((p & bit) != 0).then(|| {
                [
                    f32::from((p & 0xFF) as u8),
                    f32::from(((p >> 8) & 0xFF) as u8),
                    f32::from(((p >> 16) & 0xFF) as u8),
                ]
            })
        };
        let mut differing: Vec<(Rgb, Rgb, [u8; 3])> = Vec::new();
        let start_ly = from.saturating_sub(ma.y0);
        for ly in start_ly..ma.bh {
            let y = ma.y0 + ly;
            let row = &px_a[(ly * ma.bw) as usize..((ly + 1) * ma.bw) as usize];
            for (lx, &pt) in row.iter().enumerate() {
                if (pt & bit) == 0 {
                    continue;
                }
                let x = ma.x0 + lx as u32;
                let ta = [
                    f32::from((pt & 0xFF) as u8),
                    f32::from(((pt >> 8) & 0xFF) as u8),
                    f32::from(((pt >> 16) & 0xFF) as u8),
                ];
                let Some(tb) = at_b(x, y) else {
                    continue;
                };
                let diff: f32 = (0..3).map(|c| (ta[c] - tb[c]).abs()).sum();
                if diff >= DIFFERENT {
                    differing.push((ta, tb, fine.get_pixel(ox + x, oy + y).0));
                }
            }
        }
        let score_a = ncc(differing.iter().map(|&(ta, _, p)| (ta, p)));
        let score_b = ncc(differing.iter().map(|&(_, tb, p)| (tb, p)));
        score_a >= DETAIL.1 && score_a - score_b >= DETAIL.2
    }

    /// The only candidate left (`ranked`'s first): taken from `CLEAR.0`, or
    /// down to `SOLE` on a card of its rarity.
    fn alone(&self, ranked: &[Ranked<'_>], from: u32) -> Result<usize, Vec<usize>> {
        let &(best, score, fine, (ox, oy)) = &ranked[0];
        let on_its_card = || {
            self.rarity[best].is_some()
                && self
                    .fine_background(best, fine, ox, oy, from)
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
        let rarity = Rarity::of_background(self.fine_background(best, fine, ox, oy, from)?)?;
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
                "tests/fixtures/items-16x9-gifts-tickets.png",
                crate::List::Items,
            ),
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
            let candidates: Vec<usize> = (0..matcher.len).collect();
            let cpu = matcher.identify_looks_with_backend(&looks, &candidates, Backend::Cpu);
            let gpu = matcher.identify_looks_with_backend(&looks, &candidates, Backend::Gpu);
            assert_eq!(
                gpu, cpu,
                "GPU and CPU icon matching must agree on every card in {fixture}"
            );
            // Switching back to CPU after GPU upload (when CPU fine pixels were released) must
            // still produce identical results via on-demand fallback reconstruction.
            let cpu_after_gpu =
                matcher.identify_looks_with_backend(&looks, &candidates, Backend::Cpu);
            assert_eq!(
                cpu_after_gpu, gpu,
                "CPU fallback after GPU upload must agree on every card in {fixture}"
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
