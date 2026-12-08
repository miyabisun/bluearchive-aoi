//! Measures process Working Set, Private Bytes, startup load time, per-screen
//! recognition memory impact, and 1,000-frame steady-state stability.
//! Run with `cargo run --release --example mem_profile`.

use std::path::Path;
use std::time::Instant;

use aoi::gpu::Backend;
use aoi::keep::Kept;
use image::RgbImage;

#[derive(Debug, Clone, Copy, Default)]
struct MemSample {
    working_set_bytes: usize,
    private_bytes: usize,
}

#[cfg(windows)]
fn process_memory() -> MemSample {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmemcounters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCountersEx {
        cb: size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    // SAFETY: `counters` is a properly sized `PROCESS_MEMORY_COUNTERS_EX` passed to
    // `K32GetProcessMemoryInfo` for the current process handle.
    let ok =
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, counters.cb) };
    if ok == 0 {
        return MemSample::default();
    }
    MemSample {
        working_set_bytes: counters.working_set_size,
        private_bytes: counters.private_usage,
    }
}

#[cfg(not(windows))]
fn process_memory() -> MemSample {
    MemSample::default()
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn report(label: &str, base: MemSample) -> MemSample {
    let cur = process_memory();
    let d_ws = cur.working_set_bytes as isize - base.working_set_bytes as isize;
    let d_priv = cur.private_bytes as isize - base.private_bytes as isize;
    println!(
        "{label:<44} WS={:6.2} MB ({:+6.2})  Private={:6.2} MB ({:+6.2})",
        mb(cur.working_set_bytes),
        d_ws as f64 / (1024.0 * 1024.0),
        mb(cur.private_bytes),
        d_priv as f64 / (1024.0 * 1024.0),
    );
    cur
}

fn open_normalized(path: &Path) -> RgbImage {
    let raw = image::open(path).expect("fixture opens").to_rgb8();
    aoi::screen::normalize(&raw).into_owned()
}

fn print_stats(tag: &str, stats: aoi::MemoryStats) {
    println!(
        "   [{tag}] total={:.2} MB | items={:.2} MB, goods={:.2} MB, equip={:.2} MB, shared={:.2} MB, caches={:.2} MB, glyphs={:.2} MB ({}/4 loaded), counts={:.2} MB, strips={:.2} MB",
        mb(stats.total_bytes()),
        mb(stats.items_matcher),
        mb(stats.goods_matcher),
        mb(stats.equipment_matcher),
        mb(stats.shared_templates),
        mb(stats.catalog_caches),
        mb(stats.glyph_banks),
        stats.glyph_banks_loaded,
        mb(stats.counts_fonts),
        mb(stats.strip_bank),
    );
}

#[cfg(windows)]
fn measure_capture_pipeline(sample: &RgbImage, after_snap: MemSample) {
    use aoi::watch::gpu::{CapturePipeline, FilterMode, normalize_plan};
    if let Ok(mut pipe) = CapturePipeline::standalone() {
        let m_pipe = report("7a. after CapturePipeline::standalone()", after_snap);
        let frame_2370 =
            image::imageops::resize(sample, 2370, 1333, image::imageops::FilterType::Triangle);
        let tex = pipe.upload_rgb(&frame_2370).expect("upload 2370x1333");
        let _ = pipe.ingest(&tex, (0, 0, 2370, 1333));
        let m_ing = report("7b. after GPU ingest (2370x1333)", m_pipe);
        let (nw, nh, mode) = normalize_plan(2370, 1333);
        let mut buf = Vec::new();
        let _ = pipe.read_roi_into((0, 0, 2370, 1333), (nw, nh), mode, &mut buf);
        let m_roi = report("7c. after GPU full ROI readback", m_ing);
        let full = pipe.readback_full().expect("full readback");
        drop(full);
        let m_mcp = report("7d. after MCP readback_full() (dropped)", m_roi);
        drop(buf);
        pipe.shrink_roi();
        let _ = report("7e. after pipe.shrink_roi() (idle)", m_mcp);
        let _ = FilterMode::Copy;
    }
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixtures = root.join("tests/fixtures");

    let start_mem = report("0. startup (before Recognizer)", MemSample::default());

    aoi::icon::set_default_backend(Backend::Auto);
    let t0 = Instant::now();
    let recognizer = aoi::Recognizer::embedded().expect("embedded recognizer loads");
    let load_elapsed = t0.elapsed();
    println!("   Recognizer::embedded() elapsed: {load_elapsed:?}");
    let after_load = report("1. after Recognizer::embedded()", start_mem);
    print_stats("after load", recognizer.memory_stats());

    let t1 = Instant::now();
    let gpu_avail = aoi::gpu::available();
    println!(
        "   gpu::available() = {gpu_avail}, elapsed: {:?}",
        t1.elapsed()
    );
    let after_hub = report("2a. after gpu::available() (D3D11 hub)", after_load);

    let t2 = Instant::now();
    let _ = recognizer.catalog(aoi::List::Items).matcher().warm_gpu();
    let after_items_gpu = report("2b. after items.warm_gpu()", after_hub);
    let _ = recognizer
        .catalog(aoi::List::Equipment)
        .matcher()
        .warm_gpu();
    let after_equip_gpu = report("2c. after equipment.warm_gpu()", after_items_gpu);
    let gpu_ok = recognizer.warm_gpu();
    println!(
        "   warm_gpu() = {gpu_ok}, upload elapsed: {:?}",
        t2.elapsed()
    );
    let after_gpu = report("2d. after goods.warm_gpu() (all)", after_equip_gpu);
    print_stats("after warm_gpu", recognizer.memory_stats());

    let samples: Vec<(&str, RgbImage)> = [
        ("items", "items-16x9-list-top.png"),
        ("equipment", "equipment-16x9-top.png"),
        ("shop", "shops/daikessen.png"),
        ("student", "students/eimi.png"),
        ("other", "other/home.png"),
    ]
    .into_iter()
    .map(|(name, rel)| (name, open_normalized(&fixtures.join(rel))))
    .collect();
    let after_fixtures = report("3. after loading 5 fixture images", after_gpu);

    for (name, img) in &samples {
        std::hint::black_box(recognizer.read_frame(img));
        report(&format!("4. after read_frame({name})"), after_fixtures);
    }
    let after_screens = process_memory();

    // 1,000 continuous frames across all 5 representative screens.
    let loop_start = Instant::now();
    for i in 0..1000usize {
        let (_, img) = &samples[i % samples.len()];
        std::hint::black_box(recognizer.read_frame(img));
    }
    println!(
        "   1,000 continuous read_frame elapsed: {:?}",
        loop_start.elapsed()
    );
    let after_1000 = report("5. after 1,000 continuous frames", after_screens);
    print_stats("after 1000 frames", recognizer.memory_stats());

    // Build a full Snapshot (all items/equipment/students/shops populated).
    let mut kept = Kept::default();
    for item in recognizer.catalog(aoi::List::Items).entries() {
        kept.items.insert(item.id, aoi::quantity::Count::Exact(42));
    }
    for eq in recognizer.catalog(aoi::List::Equipment).entries() {
        kept.equipment
            .insert(eq.id, aoi::quantity::Count::Exact(12));
    }
    let snapshot = aoi::app::Snapshot::starting(&recognizer, &kept, None);
    let cloned = snapshot.clone();
    let after_snap = report("6. after Snapshot::starting + clone", after_1000);
    drop(cloned);
    drop(snapshot);

    #[cfg(windows)]
    measure_capture_pipeline(&samples[0].1, after_snap);
    #[cfg(not(windows))]
    let _ = after_snap;

    drop(samples);
    drop(recognizer);
    report("8. after dropping Recognizer", start_mem);
}
