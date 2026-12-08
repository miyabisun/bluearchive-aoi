//! Builds `data/strip.png` and `data/strip.json` for `aoi::strip::StripBank` strictly from
//! `"role": "tune"` fixtures in `tests/fixtures/shops.json` and `tests/fixtures/credits.json`.
//!
//! Evaluation fixtures (`"role": "eval"`) are never read here.
//! Run with: `cargo run --release --example build_strip`

use std::path::Path;

use aoi::{
    screen, shop,
    strip::{
        BAR_ATO_TO_DIGIT, BAR_ATO_W, BAR_DIGIT_ADV, BAR_DIGIT_W, BAR_GLYPH_H,
        BAR_KAI_FROM_DIGIT_END, BAR_KAI_W, BAR_STRIP_H, BAR_STRIP_W, GrayMode, NUM_COMMA_H,
        NUM_COMMA_RATIO, NUM_COMMA_W, NUM_DIGIT_ADV, NUM_DIGIT_H, NUM_DIGIT_W, NumberKind, Patch,
        StripBank, credit_roi, prepare_number_strip, resample_and_normalize, shop_held_roi,
        shop_price_roi, zncc_at,
    },
};
use image::{
    RgbImage,
    imageops::{FilterType, resize},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ShopFixture {
    image: String,
    role: String,
    #[serde(default)]
    held: Option<Vec<Option<u64>>>,
    offers: Vec<OfferLabel>,
}

#[derive(Deserialize)]
struct OfferLabel {
    left: u32,
    price: u32,
}

#[derive(Deserialize)]
struct CreditFixture {
    image: String,
    role: String,
    credits: Option<u64>,
}

const TUNE_SCALES: &[Option<u32>] = &[
    None,
    Some(1920),
    Some(1760),
    Some(1600),
    Some(1500),
    Some(1400),
    Some(1280),
];

fn scaled_at(image: &RgbImage, target_drawn_w: Option<u32>) -> RgbImage {
    let Some(target) = target_drawn_w else {
        return screen::normalize(image).into_owned();
    };
    let ratio = target as f32 / screen::drawn_width(image);
    let w = (image.width() as f32 * ratio).round() as u32;
    let h = (image.height() as f32 * ratio).round() as u32;
    let drawn = resize(image, w, h, FilterType::Triangle);
    screen::normalize(&drawn).into_owned()
}

/// Groups whole shop bars into reading order (top-to-bottom rows, left-to-right within each row).
fn ordered_whole_bars(image: &RgbImage) -> Vec<shop::Bar> {
    let mut whole: Vec<shop::Bar> = shop::bars(image)
        .into_iter()
        .filter(|b| shop::card_area(image, b).is_some())
        .collect();
    whole.sort_by_key(|b| b.top);
    let mut rows: Vec<Vec<shop::Bar>> = Vec::new();
    for b in whole {
        match rows.last_mut() {
            Some(row) if b.top <= row[0].top + 15 => row.push(b),
            _ => rows.push(vec![b]),
        }
    }
    for row in &mut rows {
        row.sort_by_key(|b| b.left);
    }
    rows.into_iter().flatten().collect()
}

fn crop_patch(strip: &[f32], strip_w: usize, x0: usize, y0: usize, w: usize, h: usize) -> Patch {
    let mut raw = Vec::with_capacity(w * h);
    for dy in 0..h {
        let off = (y0 + dy) * strip_w + x0;
        raw.extend_from_slice(&strip[off..off + w]);
    }
    Patch::from_raw(w, h, raw)
}

/// Clusters `samples` into at most `max_k` clean averaged prototypes using greedy farthest-first
/// seeding + 3-iteration k-means assignment in ZNCC space.
fn cluster_patches(samples: &[Patch], max_k: usize, dup_zncc: f32) -> Vec<Patch> {
    assert!(!samples.is_empty(), "cannot cluster empty patch list");
    let (w, h) = (samples[0].width, samples[0].height);
    let mean_of = |group: &[&Patch]| -> Patch {
        let mut sum = vec![0.0f32; w * h];
        for p in group {
            for (d, &v) in sum.iter_mut().zip(&p.raw) {
                *d += v;
            }
        }
        let inv = 1.0 / group.len() as f32;
        for d in &mut sum {
            *d *= inv;
        }
        Patch::from_raw(w, h, sum)
    };

    // Start with the global mean as centroid 0.
    let all_refs: Vec<&Patch> = samples.iter().collect();
    let mut centers = vec![mean_of(&all_refs)];

    while centers.len() < max_k {
        // Find sample with lowest similarity to existing centers.
        let mut worst_idx = None;
        let mut worst_sim = 1.0f32;
        for (i, s) in samples.iter().enumerate() {
            let sim = centers
                .iter()
                .map(|c| zncc_at(&s.raw, w, 0, 0, c))
                .fold(f32::NEG_INFINITY, f32::max);
            if sim < worst_sim {
                worst_sim = sim;
                worst_idx = Some(i);
            }
        }
        if worst_sim >= dup_zncc {
            break;
        }
        if let Some(idx) = worst_idx {
            centers.push(samples[idx].clone());
        } else {
            break;
        }

        // Refine centers with 3 k-means passes.
        for _ in 0..3 {
            let mut groups: Vec<Vec<&Patch>> = vec![Vec::new(); centers.len()];
            for s in samples {
                let (best_c, _) = centers
                    .iter()
                    .enumerate()
                    .map(|(ci, c)| (ci, zncc_at(&s.raw, w, 0, 0, c)))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .expect("centers non-empty");
                groups[best_c].push(s);
            }
            centers = groups
                .into_iter()
                .filter(|g| !g.is_empty())
                .map(|g| mean_of(&g))
                .collect();
        }
    }
    centers
}

fn best_band_y(
    strip: &[f32],
    strip_w: usize,
    strip_h: usize,
    x0: usize,
    x1: usize,
    band_h: usize,
) -> usize {
    let max_y = strip_h.saturating_sub(band_h);
    let mut best = (0usize, f32::NEG_INFINITY);
    for y in 0..=max_y {
        let mut s = 0.0f32;
        for r in y..y + band_h {
            for c in x0..x1.min(strip_w) {
                let v = strip[r * strip_w + c];
                if v > 0.35 {
                    s += v;
                }
            }
        }
        if s > best.1 {
            best = (y, s);
        }
    }
    best.0
}

fn active_cluster(strip: &[f32], dst_w: usize, dst_h: usize) -> Option<(usize, usize)> {
    let y0 = 2usize.min(dst_h - 1);
    let y1 = dst_h.saturating_sub(2).max(y0 + 1);
    let mut clusters: Vec<(usize, usize)> = Vec::new();
    for x in 0..dst_w {
        let mut m1 = 0.0f32;
        let mut m2 = 0.0f32;
        for y in y0..y1 {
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
    clusters.first().copied()
}

type RefineRef<'a> = (&'a [Vec<Patch>; 10], &'a [Patch]);

fn refine_number_alignment(
    strip: &[f32],
    (dst_w, dst_h): (usize, usize),
    digits_str: &str,
    total_units: f32,
    (init_start, init_adv, y_est): (f32, f32, usize),
    (d_bank, c_bank): RefineRef<'_>,
) -> (f32, f32, usize) {
    let k = digits_str.len();
    let mut best = (f32::NEG_INFINITY, init_start, init_adv, y_est);
    for dy_off in -1i32..=1 {
        let dy = (y_est as i32 + dy_off).clamp(0, (dst_h - NUM_DIGIT_H) as i32) as usize;
        for sc in [0.96f32, 0.98, 1.00, 1.02, 1.04] {
            let adv = NUM_DIGIT_ADV * sc;
            let c_adv = adv * NUM_COMMA_RATIO;
            for x_half in -4i32..=4 {
                let sx0 = init_start + x_half as f32 * 0.5;
                if sx0 < 0.0 || sx0 + total_units * adv > dst_w as f32 {
                    continue;
                }
                let mut cur_x = sx0;
                let mut score = 0.0f32;
                let mut ok = true;
                for (j, ch) in digits_str.bytes().enumerate() {
                    let d = (ch - b'0') as usize;
                    let px = (cur_x.round() as usize).min(dst_w.saturating_sub(NUM_DIGIT_W));
                    let s = d_bank[d]
                        .iter()
                        .map(|p| zncc_at(strip, dst_w, px, dy, p))
                        .fold(f32::NEG_INFINITY, f32::max);
                    if s < 0.55 {
                        ok = false;
                        break;
                    }
                    score += s;
                    cur_x += adv;
                    let rem = k - 1 - j;
                    if rem > 0 && rem.is_multiple_of(3) {
                        let cx = (cur_x.round() as usize).min(dst_w.saturating_sub(NUM_COMMA_W));
                        if dy + NUM_COMMA_H <= dst_h && !c_bank.is_empty() {
                            score += 0.25
                                * c_bank
                                    .iter()
                                    .map(|p| zncc_at(strip, dst_w, cx, dy, p))
                                    .fold(0.0f32, f32::max);
                        }
                        cur_x += c_adv;
                    }
                }
                if ok && score > best.0 {
                    best = (score, sx0, adv, dy);
                }
            }
        }
    }
    (best.1, best.2, best.3)
}

fn collect_number_samples(
    strip: &[f32],
    (dst_w, dst_h): (usize, usize),
    value: u64,
    refine_bank: Option<RefineRef<'_>>,
    out_digits: &mut [Vec<Patch>; 10],
    out_commas: &mut Vec<Patch>,
) {
    let Some((c_left, c_right)) = active_cluster(strip, dst_w, dst_h) else {
        return;
    };
    let digits_str = value.to_string();
    let k = digits_str.len();
    let commas = (k - 1) / 3;
    let total_units = k as f32 + NUM_COMMA_RATIO * commas as f32;

    let first_is_one = digits_str.as_bytes()[0] == b'1';
    let last_is_one = digits_str.as_bytes()[k - 1] == b'1';
    let init_start = (c_left as f32 - if first_is_one { 2.0 } else { 0.7 }).max(0.0);
    let init_end = (c_right as f32 + if last_is_one { 2.4 } else { 0.7 }).min(dst_w as f32);
    let init_adv =
        ((init_end - init_start) / total_units).clamp(NUM_DIGIT_ADV * 0.90, NUM_DIGIT_ADV * 1.10);
    let y_est = best_band_y(strip, dst_w, dst_h, c_left, c_right, NUM_DIGIT_H);

    let (best_start, best_adv, best_y) = if let Some(bank) = refine_bank {
        refine_number_alignment(
            strip,
            (dst_w, dst_h),
            &digits_str,
            total_units,
            (init_start, init_adv, y_est),
            bank,
        )
    } else {
        (init_start, init_adv, y_est)
    };

    let c_adv = best_adv * NUM_COMMA_RATIO;
    let mut cur_x = best_start;
    for (j, ch) in digits_str.bytes().enumerate() {
        let d = (ch - b'0') as usize;
        let px = cur_x.round() as usize;
        if px + NUM_DIGIT_W <= dst_w && best_y + NUM_DIGIT_H <= dst_h {
            out_digits[d].push(crop_patch(
                strip,
                dst_w,
                px,
                best_y,
                NUM_DIGIT_W,
                NUM_DIGIT_H,
            ));
        }
        cur_x += best_adv;
        let rem = k - 1 - j;
        if rem > 0 && rem.is_multiple_of(3) {
            let cx = cur_x.round() as usize;
            if cx + NUM_COMMA_W <= dst_w && best_y + NUM_COMMA_H <= dst_h {
                out_commas.push(crop_patch(
                    strip,
                    dst_w,
                    cx,
                    best_y,
                    NUM_COMMA_W,
                    NUM_COMMA_H,
                ));
            }
            cur_x += c_adv;
        }
    }
}

fn bootstrap_bar_anchors(tune_shops: &[(&ShopFixture, RgbImage)]) -> (Patch, Patch) {
    let mut boot_ato = Vec::new();
    let mut boot_kai = Vec::new();
    for (fx, raw_img) in tune_shops {
        let img = scaled_at(raw_img, None);
        let bars = ordered_whole_bars(&img);
        if bars.len() != fx.offers.len() {
            continue;
        }
        for (b, off) in bars.iter().zip(&fx.offers) {
            let rect = (
                b.left as f32,
                b.top as f32,
                b.right as f32,
                (b.bottom + 1) as f32,
            );
            let Some(strip) = resample_and_normalize(
                &img,
                rect,
                (BAR_STRIP_W, BAR_STRIP_H),
                GrayMode::BarLum,
                32.0,
            ) else {
                continue;
            };
            let k = off.left.to_string().len();
            let y0 = best_band_y(&strip, BAR_STRIP_W, BAR_STRIP_H, 18, 170, BAR_GLYPH_H);
            let Some(first_ink) = (16..50)
                .find(|&x| (y0..y0 + BAR_GLYPH_H).any(|y| strip[y * BAR_STRIP_W + x] >= 0.45))
            else {
                continue;
            };
            let ato_x = first_ink - 1;
            let kai_x = (ato_x as f32 + BAR_ATO_TO_DIGIT + k as f32 * BAR_DIGIT_ADV
                - BAR_KAI_FROM_DIGIT_END)
                .round() as usize;
            if ato_x + BAR_ATO_W <= BAR_STRIP_W && kai_x + BAR_KAI_W <= BAR_STRIP_W {
                boot_ato.push(crop_patch(
                    &strip,
                    BAR_STRIP_W,
                    ato_x,
                    y0,
                    BAR_ATO_W,
                    BAR_GLYPH_H,
                ));
                boot_kai.push(crop_patch(
                    &strip,
                    BAR_STRIP_W,
                    kai_x,
                    y0,
                    BAR_KAI_W,
                    BAR_GLYPH_H,
                ));
            }
        }
    }
    (
        cluster_patches(&boot_ato, 1, 0.99)[0].clone(),
        cluster_patches(&boot_kai, 1, 0.99)[0].clone(),
    )
}

fn collect_bar_samples(
    tune_shops: &[(&ShopFixture, RgbImage)],
    ato_seed: &Patch,
    kai_seed: &Patch,
) -> (Vec<Patch>, Vec<Patch>, [Vec<Patch>; 10]) {
    let mut ato_samples = Vec::new();
    let mut kai_samples = Vec::new();
    let mut bar_digit_samples: [Vec<Patch>; 10] = std::array::from_fn(|_| Vec::new());

    for &scale_w in TUNE_SCALES {
        for (fx, raw_img) in tune_shops {
            let img = scaled_at(raw_img, scale_w);
            let anchored_bars = anchor_tune_bars(&img, ato_seed, kai_seed);
            if anchored_bars.len() != fx.offers.len() {
                continue;
            }
            for ((strip, b_ato, b_kai), off) in anchored_bars.into_iter().zip(&fx.offers) {
                let s = off.left.to_string();
                let k = s.len();
                let d_left = b_ato.0 as f32 + BAR_ATO_TO_DIGIT;
                let span = (b_kai.0 as f32 + BAR_KAI_FROM_DIGIT_END) - d_left;
                if (span - k as f32 * BAR_DIGIT_ADV).abs() > 2.6 {
                    continue;
                }
                ato_samples.push(crop_patch(
                    &strip,
                    BAR_STRIP_W,
                    b_ato.0,
                    b_ato.1,
                    BAR_ATO_W,
                    BAR_GLYPH_H,
                ));
                kai_samples.push(crop_patch(
                    &strip,
                    BAR_STRIP_W,
                    b_kai.0,
                    b_kai.1,
                    BAR_KAI_W,
                    BAR_GLYPH_H,
                ));
                let step = span / k as f32;
                for (j, ch) in s.bytes().enumerate() {
                    let d = (ch - b'0') as usize;
                    let dx = (d_left + j as f32 * step).round() as usize;
                    if dx + BAR_DIGIT_W <= BAR_STRIP_W {
                        bar_digit_samples[d].push(crop_patch(
                            &strip,
                            BAR_STRIP_W,
                            dx,
                            b_ato.1,
                            BAR_DIGIT_W,
                            BAR_GLYPH_H,
                        ));
                    }
                }
            }
        }
    }
    (ato_samples, kai_samples, bar_digit_samples)
}

type AnchoredBar = (Vec<f32>, (usize, usize, f32), (usize, usize, f32));

fn anchor_tune_bars(img: &RgbImage, ato_seed: &Patch, kai_seed: &Patch) -> Vec<AnchoredBar> {
    let mut anchored = Vec::new();
    for b in ordered_whole_bars(img) {
        let rect = (
            b.left as f32,
            b.top as f32,
            b.right as f32,
            (b.bottom + 1) as f32,
        );
        let Some(strip) = resample_and_normalize(
            img,
            rect,
            (BAR_STRIP_W, BAR_STRIP_H),
            GrayMode::BarLum,
            32.0,
        ) else {
            continue;
        };
        let mut b_ato = (0usize, 0usize, f32::NEG_INFINITY);
        for y in 0..=(BAR_STRIP_H - BAR_GLYPH_H) {
            for x in 14..=42 {
                let s = zncc_at(&strip, BAR_STRIP_W, x, y, ato_seed);
                if s > b_ato.2 {
                    b_ato = (x, y, s);
                }
            }
        }
        let mut b_kai = (0usize, 0usize, f32::NEG_INFINITY);
        for y in b_ato.1.saturating_sub(1)..=(b_ato.1 + 1).min(BAR_STRIP_H - BAR_GLYPH_H) {
            for x in 70..=106 {
                let s = zncc_at(&strip, BAR_STRIP_W, x, y, kai_seed);
                if s > b_kai.2 {
                    b_kai = (x, y, s);
                }
            }
        }
        if b_ato.2 >= 0.65 && b_kai.2 >= 0.65 {
            anchored.push((strip, b_ato, b_kai));
        }
    }
    anchored
}

fn sample_roi_number(
    img: &RgbImage,
    (rect, cap_h): ((f32, f32, f32, f32), f32),
    kind: NumberKind,
    val: u64,
    ref_arg: Option<RefineRef<'_>>,
    num_digits: &mut [Vec<Patch>; 10],
    num_commas: &mut Vec<Patch>,
) {
    if let Some((strip, dw, dh)) = prepare_number_strip(img, rect, cap_h, kind) {
        collect_number_samples(&strip, (dw, dh), val, ref_arg, num_digits, num_commas);
    }
}

fn build_ui_number_bank(
    tune_shops: &[(&ShopFixture, RgbImage)],
    tune_credits: &[(&CreditFixture, RgbImage)],
) -> ([Vec<Patch>; 10], Vec<Patch>) {
    let mut current_refine: Option<([Vec<Patch>; 10], Vec<Patch>)> = None;
    for _pass in 0..2 {
        let mut num_digits: [Vec<Patch>; 10] = std::array::from_fn(|_| Vec::new());
        let mut num_commas: Vec<Patch> = Vec::new();
        let ref_arg = current_refine.as_ref().map(|(d, c)| (d, c.as_slice()));

        for &scale_w in TUNE_SCALES {
            for (fx, raw_img) in tune_credits {
                let Some(val) = fx.credits else { continue };
                let img = scaled_at(raw_img, scale_w);
                let u = screen::unit(img.width(), img.height());
                if let Some(roi) = credit_roi(img.width(), img.height(), u) {
                    sample_roi_number(
                        &img,
                        roi,
                        NumberKind::Credits,
                        val,
                        ref_arg,
                        &mut num_digits,
                        &mut num_commas,
                    );
                }
            }
            for (fx, raw_img) in tune_shops {
                let img = scaled_at(raw_img, scale_w);
                let u = screen::unit(img.width(), img.height());
                if let Some(held_list) = &fx.held {
                    for (&at, &val_opt) in shop::coins_at(held_list.len()).iter().zip(held_list) {
                        if let (Some(val), Some(roi)) = (val_opt, shop_held_roi(img.width(), u, at))
                        {
                            sample_roi_number(
                                &img,
                                roi,
                                NumberKind::ShopHeld,
                                val,
                                ref_arg,
                                &mut num_digits,
                                &mut num_commas,
                            );
                        }
                    }
                }
                let bars = ordered_whole_bars(&img);
                if bars.len() == fx.offers.len() {
                    for (b, off) in bars.iter().zip(&fx.offers) {
                        if let Some(roi) = shop_price_roi(u, b) {
                            sample_roi_number(
                                &img,
                                roi,
                                NumberKind::ShopPrice,
                                u64::from(off.price),
                                ref_arg,
                                &mut num_digits,
                                &mut num_commas,
                            );
                        }
                    }
                }
            }
        }
        let clustered_digits: [Vec<Patch>; 10] =
            std::array::from_fn(|d| cluster_patches(&num_digits[d], 4, 0.965));
        let clustered_commas = cluster_patches(&num_commas, 3, 0.95);
        current_refine = Some((clustered_digits, clustered_commas));
    }
    current_refine.expect("two passes completed")
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixtures_dir = root.join("tests/fixtures");
    let shops: Vec<ShopFixture> = serde_json::from_str(
        &std::fs::read_to_string(fixtures_dir.join("shops.json")).expect("reads shops.json"),
    )
    .expect("parses shops.json");
    let credits: Vec<CreditFixture> = serde_json::from_str(
        &std::fs::read_to_string(fixtures_dir.join("credits.json")).expect("reads credits.json"),
    )
    .expect("parses credits.json");

    let tune_shops: Vec<(&ShopFixture, RgbImage)> = shops
        .iter()
        .filter(|f| f.role == "tune")
        .map(|f| {
            (
                f,
                image::open(fixtures_dir.join(&f.image))
                    .expect("opens tune shop")
                    .to_rgb8(),
            )
        })
        .collect();
    let tune_credits: Vec<(&CreditFixture, RgbImage)> = credits
        .iter()
        .filter(|f| f.role == "tune")
        .map(|f| {
            (
                f,
                image::open(fixtures_dir.join(&f.image))
                    .expect("opens tune credit")
                    .to_rgb8(),
            )
        })
        .collect();

    println!(
        "Building StripBank from {} tune shop fixtures and {} tune credit fixtures...",
        tune_shops.len(),
        tune_credits.len()
    );

    let (ato_seed, kai_seed) = bootstrap_bar_anchors(&tune_shops);
    let (ato_samples, kai_samples, bar_digit_samples) =
        collect_bar_samples(&tune_shops, &ato_seed, &kai_seed);
    let (num_digits, num_commas) = build_ui_number_bank(&tune_shops, &tune_credits);

    let bank = StripBank {
        ato: cluster_patches(&ato_samples, 2, 0.97),
        kai: cluster_patches(&kai_samples, 2, 0.97),
        bar_digits: std::array::from_fn(|d| cluster_patches(&bar_digit_samples[d], 4, 0.965)),
        num_digits,
        num_commas,
    };

    let (atlas, index) = bank.encode();
    let data_dir = root.join("data");
    atlas
        .save(data_dir.join("strip.png"))
        .expect("writes data/strip.png");
    let json = serde_json::to_string(&index).expect("serializes data/strip.json");
    std::fs::write(data_dir.join("strip.json"), format!("{json}\n"))
        .expect("writes data/strip.json");

    println!(
        "Wrote data/strip.png ({}x{}) and data/strip.json (heap={} bytes)",
        atlas.width(),
        atlas.height(),
        bank.heap_bytes()
    );
    for d in 0..10 {
        println!(
            "  digit {d}: bar_protos={}, num_protos={}",
            bank.bar_digits[d].len(),
            bank.num_digits[d].len()
        );
    }
    println!(
        "  ato={}, kai={}, commas={}",
        bank.ato.len(),
        bank.kai.len(),
        bank.num_commas.len()
    );
}
