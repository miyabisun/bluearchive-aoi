//! Times `Recognizer::read_frame` and its stages across list, shop, student,
//! and other fixture screenshots (cold and warm cache, GPU and CPU backends).
//! Run with `cargo run --release --example time_read`.

use std::path::Path;
use std::time::{Duration, Instant};

use aoi::gpu::Backend;
use image::RgbImage;

fn open_normalized(path: &Path) -> RgbImage {
    let raw = image::open(path).expect("the image opens").to_rgb8();
    aoi::screen::normalize(&raw).into_owned()
}

fn time_avg(runs: u32, mut f: impl FnMut()) -> Duration {
    let started = Instant::now();
    for _ in 0..runs {
        f();
    }
    started.elapsed() / runs
}

fn measure_backend(label: &str, backend: Backend, data: &Path, fixtures: &Path) {
    aoi::icon::set_default_backend(backend);
    println!(
        "\n=== Backend: {label} (gpu::available() = {}) ===",
        aoi::gpu::available()
    );

    let started = Instant::now();
    let recognizer = aoi::Recognizer::load(data).expect("the recognizer loads data/");
    println!("load: {:?}", started.elapsed());

    // Pre-warm GPU template uploads once so cold-frame timings measure per-frame work.
    let warmup_items = open_normalized(&fixtures.join("items-16x9-secretstone.png"));
    let warmup_equip = open_normalized(&fixtures.join("equipment-16x9-top.png"));
    let warmup_shop = open_normalized(&fixtures.join("shops/jukutatsu.png"));
    std::hint::black_box(recognizer.read_frame(&warmup_items));
    std::hint::black_box(recognizer.read_frame(&warmup_equip));
    std::hint::black_box(recognizer.read_frame(&warmup_shop));

    println!("\n--- list fixtures (cold-cards vs warm vs grid::find_cards) ---");
    let mut list_paths: Vec<_> = std::fs::read_dir(fixtures)
        .expect("the folder lists")
        .filter_map(|e| {
            let p = e.expect("the folder entry reads").path();
            p.extension().is_some_and(|ext| ext == "png").then_some(p)
        })
        .collect();
    list_paths.sort();

    for path in &list_paths {
        let norm = open_normalized(path);
        // Fresh recognizer for cold card matching (with one-time GPU upload warmed up).
        let cold_rec = aoi::Recognizer::load(data).expect("cold recognizer loads");
        if backend == Backend::Gpu {
            cold_rec.warm_gpu();
        }
        let cold_start = Instant::now();
        std::hint::black_box(cold_rec.read_frame(&norm));
        let cold = cold_start.elapsed();

        let runs = 20;
        std::hint::black_box(recognizer.read_frame(&norm));
        let warm = time_avg(runs, || {
            std::hint::black_box(recognizer.read_frame(&norm));
        });
        let grid = time_avg(runs, || {
            std::hint::black_box(aoi::grid::find_cards(&norm));
        });
        let name = path
            .file_name()
            .expect("a file in a folder has a name")
            .to_string_lossy();
        println!("{name}: cold={cold:?}, warm={warm:?}, grid={grid:?}");
    }

    println!("\n--- representative screens (read_frame) ---");
    let samples = [
        ("shop (daikessen)", "shops/daikessen.png"),
        ("shop (jukutatsu-credits)", "shops/jukutatsu-credits.png"),
        ("shop (souryokusen-2-eval)", "shops/souryokusen-2-eval.png"),
        ("student (eimi)", "students/eimi.png"),
        ("student (hoshino)", "students/hoshino.png"),
        ("other (home)", "other/home.png"),
        ("other (momotalk)", "other/momotalk.png"),
        ("other (event-stages)", "other/event-stages.png"),
        ("title (schedule)", "titles/schedule.png"),
        ("title (ninmu-normal)", "titles/ninmu-normal.png"),
    ];
    for (name, rel) in samples {
        let image = open_normalized(&fixtures.join(rel));
        let cold_rec = aoi::Recognizer::load(data).expect("cold recognizer loads");
        if backend == Backend::Gpu {
            cold_rec.warm_gpu();
        }
        let cold_start = Instant::now();
        let kind = cold_rec.read_frame(&image);
        let cold = cold_start.elapsed();
        let runs = 20;
        std::hint::black_box(recognizer.read_frame(&image));
        let warm = time_avg(runs, || {
            std::hint::black_box(recognizer.read_frame(&image));
        });
        let place = time_avg(runs, || {
            std::hint::black_box(aoi::watch::place_of(&recognizer, &image));
        });
        let tag = match kind {
            Some(aoi::Frame::List(l, c, _)) => format!("List({l:?}, {} cells)", c.len()),
            Some(aoi::Frame::Student(id, _)) => format!("Student({id:?})"),
            Some(aoi::Frame::Shop(s)) => format!("Shop({}, {} offers)", s.shop, s.offers.len()),
            None => "None".to_owned(),
        };
        println!("{name}: cold={cold:?}, warm={warm:?}, place={place:?} [{tag}]");
    }
}

#[cfg(windows)]
fn measure_gpu_capture(fixtures: &Path) {
    use aoi::watch::gpu::{CapturePipeline, Ingest, normalize_plan};

    println!("\n=== GPU-Resident Capture Pipeline (2370x1333 RGBA8, ~12.6 MB) ===");
    let Ok(mut pipe) = CapturePipeline::standalone() else {
        println!("GPU capture pipeline unavailable");
        return;
    };
    let raw = image::open(fixtures.join("items-16x9-list-top.png"))
        .expect("fixture opens")
        .to_rgb8();
    let frame_2370 =
        image::imageops::resize(&raw, 2370, 1333, image::imageops::FilterType::Triangle);
    let tex = pipe.upload_rgb(&frame_2370).expect("upload 2370x1333");
    assert_eq!(
        pipe.ingest(&tex, (0, 0, 2370, 1333))
            .expect("initial ingest"),
        Ingest::Changed {
            width: 2370,
            height: 1333
        },
        "first frame is Changed"
    );

    // Warm up diff path, then time 100 static frames.
    for _ in 0..5 {
        assert_eq!(
            pipe.ingest(&tex, (0, 0, 2370, 1333)).expect("warm diff"),
            Ingest::Unchanged,
            "identical frame is Unchanged"
        );
    }
    let static_skip = time_avg(100, || {
        std::hint::black_box(pipe.ingest(&tex, (0, 0, 2370, 1333)).expect("diff"));
    });
    println!("static frame diff-skip (2370x1333): {static_skip:?}");

    let (norm_w, norm_h, mode) = normalize_plan(2370, 1333);
    let strip_h = 98u32;
    let src_strip_h = ((strip_h as f32 * 1333.0 / norm_h as f32).ceil() as u32).min(1333);
    let mut strip_buf = Vec::new();
    let gpu_top_strip = time_avg(50, || {
        pipe.read_roi_into(
            (0, 0, 2370, src_strip_h),
            (norm_w, strip_h),
            mode,
            &mut strip_buf,
        )
        .expect("top strip");
        std::hint::black_box(strip_buf.len());
    });
    let shop_probe = time_avg(50, || {
        std::hint::black_box(pipe.has_shop_menu().expect("shop probe"));
    });
    println!("GPU top-bar ROI resize+readback ({norm_w}x{strip_h}): {gpu_top_strip:?}");
    println!("GPU shop-menu probe (4-byte readback): {shop_probe:?}");

    let mut norm_buf = Vec::new();
    let gpu_full_norm = time_avg(50, || {
        pipe.read_roi_into((0, 0, 2370, 1333), (norm_w, norm_h), mode, &mut norm_buf)
            .expect("full normalize");
        std::hint::black_box(norm_buf.len());
    });
    let cpu_full_norm = time_avg(20, || {
        std::hint::black_box(aoi::screen::normalize(&frame_2370));
    });
    println!(
        "normalize 2370x1333 -> {norm_w}x{norm_h}: GPU={gpu_full_norm:?} vs CPU={cpu_full_norm:?}"
    );

    let mcp_readback = time_avg(20, || {
        std::hint::black_box(pipe.readback_full().expect("mcp readback"));
    });
    println!("on-demand MCP full readback (2370x1333): {mcp_readback:?}");
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let data = root.join("data");
    let fixtures = root.join("tests/fixtures");

    #[cfg(windows)]
    measure_gpu_capture(&fixtures);
    measure_backend("GPU", Backend::Gpu, &data, &fixtures);
    measure_backend("CPU", Backend::Cpu, &data, &fixtures);
}
