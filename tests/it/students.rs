//! The student screen read against screenshots labeled by eye
//! (tests/fixtures/students.json): every field reads right or unknown, never wrong.

use std::path::Path;

use aoi::student::{self, Label, LevelLabel, Training};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn labels() -> Vec<Label> {
    serde_json::from_str(
        &std::fs::read_to_string(root().join("tests/fixtures/students.json"))
            .expect("the file reads"),
    )
    .expect("the JSON parses")
}

/// A labeled screen's picture, as it was drawn.
fn drawn(image: &str) -> image::RgbImage {
    image::open(root().join("tests/fixtures").join(image))
        .expect("the image opens")
        .to_rgb8()
}

/// The fields of a training, named, each `None` when unknown.
fn fields(t: &Training) -> Vec<(String, Option<String>)> {
    let show = |v: Option<String>| v;
    let mut out = vec![
        ("level".to_owned(), show(t.level.map(|v| v.to_string()))),
        ("rarity".to_owned(), t.rarity.map(|v| v.to_string())),
        ("bond".to_owned(), t.bond.map(|v| v.to_string())),
        ("weapon".to_owned(), t.weapon.map(|w| format!("{w:?}"))),
        ("gear".to_owned(), t.gear.map(|v| v.to_string())),
    ];
    for (i, s) in t.skills.iter().enumerate() {
        out.push((format!("skill {i}"), s.map(|v| v.to_string())));
    }
    for (i, e) in t.equipment.iter().enumerate() {
        out.push((format!("equipment {i}"), e.map(|g| format!("{g:?}"))));
    }
    for (i, a) in t.ability.iter().enumerate() {
        out.push((format!("ability {i}"), a.map(|v| v.to_string())));
    }
    out
}

/// Every field of the labeled screens reads right or not at all, and nearly
/// every one right: at most `UNKNOWN` of them unknown (measured on
/// 2026-10-16, read as Aoi reads them, scaled down to Full HD: 3 of 945).
#[test]
fn every_field_reads_right_or_unknown() {
    const UNKNOWN: f32 = 0.05;
    let recognizer = recognizer();
    let (mut wrong, mut unknown, mut total) = (Vec::new(), Vec::new(), 0);
    for label in labels() {
        let image = image::open(root().join("tests/fixtures").join(&label.image))
            .unwrap()
            .to_rgb8();
        // As Aoi reads it, scaled down to a width read at.
        let image = aoi::screen::normalize(&image).into_owned();
        let read = fields(&student::read(&image, recognizer.references(&image).1));
        let want = fields(&label.training());
        for ((name, got), (_, want)) in read.into_iter().zip(want) {
            total += 1;
            match got {
                None => unknown.push(format!("{} {name}", label.image)),
                Some(got) if Some(&got) != want.as_ref() => {
                    wrong.push(format!(
                        "{} {name}: read {got}, is {}",
                        label.image,
                        want.unwrap()
                    ));
                }
                Some(_) => {}
            }
        }
    }
    if unknown.len() as f32 > UNKNOWN * total as f32 {
        wrong.push(format!(
            "{} of {total} fields unknown:\n{}",
            unknown.len(),
            unknown.join("\n")
        ));
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A phone's stream reads every field of the student screen right: a Pixel
/// 9's (2424 by 1080), H.264 as Aoi records it at its own size, its smallest
/// digits (the bond's, the weapon's level) among them; and the same sent 1920
/// by 854, as a phone sending fewer lines does, read at 1600.
#[test]
fn a_phone_stream_reads_every_field() {
    let recognizer = recognizer();
    let mut wrong = Vec::new();
    for label in labels()
        .into_iter()
        .filter(|l| l.image.starts_with("android/pixel9-"))
    {
        let image = image::open(root().join("tests/fixtures").join(&label.image))
            .unwrap()
            .to_rgb8();
        let image = aoi::screen::normalize(&image).into_owned();
        let read = fields(&student::read(&image, recognizer.references(&image).1));
        for ((name, got), (_, want)) in read.into_iter().zip(fields(&label.training())) {
            if got != want {
                wrong.push(format!("{} {name}: read {got:?}, is {want:?}", label.image));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A screen of any width read, and any between them (a window as it was
/// resized), reads every field of the student screen right or not at all,
/// and at each width at least `LEAST` of them right. Measured on 2026-10-16
/// over the fixtures at widths from 1500 to 2220, every 20: 91% to 99.8%.
/// (At 1800 a "Lv.20" whose "2" came apart read "Lv.0", at 1830 a stream's
/// "Lv.70" read "Lv.1", at 1520 a tablet's "Lv.65" "Lv.6", at 1680 its
/// "Lv.20" "Lv.211".)
#[test]
fn a_smaller_screen_reads_fields_right_or_not_at_all() {
    const LEAST: f32 = 0.85;
    const WIDTHS: [u32; 14] = [
        2222, 2100, 1920, 1830, 1800, 1760, 1680, 1600, 1550, 1520, 1500, 1440, 1360, 1280,
    ];
    let recognizer = recognizer();
    // Each screen opened once and drawn at every width, the screens side by side: at each
    // width, the fields read right, the fields there are, and those read wrong.
    let screens = crate::common::each(&labels(), |label| {
        let drawn = drawn(&label.image);
        WIDTHS.map(|width| {
            let image = crate::common::drawn_at(&drawn, width);
            let read = fields(&student::read(&image, recognizer.references(&image).1));
            let (mut right, mut total, mut wrong) = (0, 0, Vec::new());
            for ((name, got), (_, want)) in read.into_iter().zip(fields(&label.training())) {
                total += 1;
                if got.is_some() && got != want {
                    wrong.push(format!(
                        "{width} {} {name}: read {got:?}, is {want:?}",
                        label.image
                    ));
                } else if got.is_some() {
                    right += 1;
                }
            }
            (right, total, wrong)
        })
    });
    let mut wrong = Vec::new();
    for (at, width) in WIDTHS.into_iter().enumerate() {
        let (mut right, mut total) = (0, 0);
        for screen in &screens {
            let (r, t, w) = &screen[at];
            (right, total) = (right + r, total + t);
            wrong.extend(w.iter().cloned());
        }
        if (right as f32) < LEAST * total as f32 {
            wrong.push(format!("{width}: {right} of {total} fields read"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

fn recognizer() -> &'static aoi::Recognizer {
    crate::common::recognizer()
}

/// Every student screen is told as such, its student named right or not at
/// all, and nearly all of them named (41 of 42 on 2026-10-15).
#[test]
fn each_student_screen_names_its_student() {
    let recognizer = recognizer();
    let read = crate::common::each(&labels(), |label| {
        // As Aoi reads it, scaled down to a width read at.
        let image = aoi::screen::normalize(&drawn(&label.image)).into_owned();
        match recognizer.read_frame(&image) {
            Some(aoi::Frame::Student(id, _)) => id,
            other => panic!("{}: {other:?}", label.image),
        }
    });
    let (mut named, mut screens) = (0, 0);
    for (label, id) in labels().iter().zip(read) {
        screens += 1;
        if let Some(id) = id {
            assert_eq!(id, label.id, "{}", label.image);
            named += 1;
        }
    }
    assert!(named * 10 >= screens * 9, "{named} of {screens} named");
}

/// The name plates labeled: the student screens' and the plates alone
/// (`tests/fixtures/names.json`, from a tablet), each image with its student.
fn plates() -> Vec<(String, i64)> {
    #[derive(serde::Deserialize)]
    struct Plate {
        image: String,
        id: i64,
    }
    let alone: Vec<Plate> = serde_json::from_str(
        &std::fs::read_to_string(root().join("tests/fixtures/names.json")).expect("the file reads"),
    )
    .expect("the JSON parses");
    labels()
        .into_iter()
        .map(|l| (l.image, l.id))
        .chain(alone.into_iter().map(|p| (p.image, p.id)))
        .collect()
}

/// Every name plate names its student, as Aoi reads it and drawn at Full HD.
#[test]
fn every_name_plate_names_its_student() {
    let recognizer = recognizer();
    let wrong: Vec<String> = crate::common::each(&plates(), |(path, id)| {
        let image = drawn(path);
        let mut wrong = Vec::new();
        for image in [
            aoi::screen::normalize(&image).into_owned(),
            crate::common::drawn_at(&image, 1920),
        ] {
            let glyphs = recognizer.references(&image).0;
            let named = student::name::read(&image, glyphs, &glyphs.index.names);
            if named != Some(*id) {
                wrong.push(format!("{path} {}: {named:?}", image.width()));
            }
        }
        wrong
    })
    .concat();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A student missing from the snapshot (a new release) is never named as
/// another: each labeled student is left out in turn.
#[test]
fn a_student_missing_from_the_snapshot_is_never_named_as_another() {
    let recognizer = recognizer();
    let plates = plates();
    let named = crate::common::each(&plates, |(path, id)| {
        // As Aoi reads it, scaled down to a width read at.
        let image = aoi::screen::normalize(&drawn(path)).into_owned();
        let glyphs = recognizer.references(&image).0;
        let name = &recognizer
            .students()
            .iter()
            .find(|(student, _)| student == id)
            .unwrap()
            .1;
        let others = glyphs.index.names.iter().filter(|w| w.text != *name);
        student::name::read(&image, glyphs, others)
    });
    for ((path, _), named) in plates.iter().zip(named) {
        assert_eq!(named, None, "{path}");
    }
}

/// On a smaller screen (a phone's, or a stream of one) as well, a student
/// missing from the snapshot is never named as another, and one in it is
/// named right or not at all.
#[test]
fn a_smaller_screen_names_its_student_right_or_not_at_all() {
    const WIDTHS: [u32; 10] = [2222, 2100, 1920, 1760, 1600, 1550, 1500, 1440, 1360, 1280];
    let recognizer = recognizer();
    // Each screen opened once and drawn at every width, the screens side by side.
    let screens = crate::common::each(&labels(), |label| {
        let drawn = drawn(&label.image);
        WIDTHS.map(|width| {
            let image = crate::common::drawn_at(&drawn, width);
            let glyphs = recognizer.references(&image).0;
            let name = &recognizer
                .students()
                .iter()
                .find(|(id, _)| *id == label.id)
                .unwrap()
                .1;
            let mut wrong = Vec::new();
            if let Some(id) = student::name::read(&image, glyphs, &glyphs.index.names)
                && id != label.id
            {
                wrong.push(format!("{width} {}: {id}", label.image));
            }
            let others = glyphs.index.names.iter().filter(|w| w.text != *name);
            if let Some(id) = student::name::read(&image, glyphs, others) {
                wrong.push(format!("{width} {} left out: {id}", label.image));
            }
            wrong
        })
    });
    let wrong: Vec<String> = (0..WIDTHS.len())
        .flat_map(|at| screens.iter().flat_map(move |screen| screen[at].clone()))
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Lists are never read as a student screen, nor other screens.
#[test]
fn other_screens_are_no_student_screen() {
    let recognizer = recognizer();
    let dir = root().join("tests/fixtures");
    for name in [
        "items-16x9-secretstone.png",
        "items-4x3-ooparts.png",
        "equipment-16x9-end.png",
        "other/home.png",
        "other/momotalk.png",
        "other/event-stages.png",
    ] {
        let image = image::open(dir.join(name)).unwrap().to_rgb8();
        assert!(recognizer.read_student(&image).is_none(), "{name}");
    }
}

/// The glyph bank holds every student's name: it was built again after
/// SchaleDB's students last changed (`examples/build_glyphs.rs`).
#[test]
fn every_student_has_a_name_to_be_told_by() {
    let recognizer = recognizer();
    let words = &recognizer.glyphs().index.names;
    for (id, name) in recognizer.students() {
        assert!(words.iter().any(|w| w.text == *name), "{id} {name}");
    }
}

/// The banks name every student the data lists, a name two ids share under
/// the lower: rebuild them (`build_glyphs`) once SchaleDB's students change.
#[test]
fn the_banks_name_the_students_the_data_lists() {
    let recognizer = recognizer();
    let mut lowest: std::collections::BTreeMap<&str, i64> = std::collections::BTreeMap::new();
    for (id, name) in recognizer.students() {
        let at = lowest.entry(name.as_str()).or_insert(*id);
        *at = (*at).min(*id);
    }
    let named: std::collections::BTreeMap<&str, i64> = recognizer
        .glyphs()
        .index
        .names
        .iter()
        .map(|w| (w.text.as_str(), w.id))
        .collect();
    let differ: Vec<_> = named
        .iter()
        .filter(|(name, id)| lowest.get(*name) != Some(*id))
        .chain(lowest.iter().filter(|(name, _)| !named.contains_key(*name)))
        .collect();
    assert!(differ.is_empty(), "rebuild the banks: {differ:?}");
}

fn weapon_blue(c: [u8; 3]) -> bool {
    c[2] > 220 && c[1] > 180 && c[0] < 180
}

/// The weapon's stars are counted on every screen with a weapon, Eimi's too:
/// the tag hanging from her gun beside them is no star.
#[test]
fn the_weapon_stars_read_on_every_screen() {
    let recognizer = recognizer();
    for label in labels() {
        let image = image::open(root().join("tests/fixtures").join(&label.image))
            .unwrap()
            .to_rgb8();
        // As Aoi reads it, scaled down to a width read at.
        let image = aoi::screen::normalize(&image).into_owned();
        let read = student::read(&image, recognizer.references(&image).1);
        // Read right or not at all; Eimi's, with the tag beside, read.
        if read.weapon.is_some() || label.image.ends_with("eimi.png") {
            assert_eq!(read.weapon, label.training().weapon, "{}", label.image);
        }
    }
}

/// No weapon has five stars yet, but one may: Eimi's four with a fifth pasted
/// a star's pitch left of them read as five.
#[test]
fn a_fifth_weapon_star_counts() {
    let mut image = image::open(root().join("tests/fixtures/students/eimi.png"))
        .unwrap()
        .to_rgb8();
    // The stars stand right-aligned 0.0228 window heights apart, in the rows
    // 0.711 to 0.734 down, ending left of the light blue 固有武器 button
    // (0.258 window heights from the right edge).
    let (h, pitch) = (
        image.height() as f32,
        (0.0228 * image.height() as f32).round() as u32,
    );
    let rows = (0.711 * h) as u32..(0.734 * h) as u32;
    let right = (0..(image.width() as f32 - 0.258 * h) as u32)
        .rev()
        .find(|&x| rows.clone().any(|y| weapon_blue(image.get_pixel(x, y).0)))
        .unwrap();
    let left_star = right + 1 - 4 * pitch;
    for x in left_star..left_star + pitch {
        for y in rows.clone() {
            let p = *image.get_pixel(x, y);
            image.put_pixel(x - pitch, y, p);
        }
    }
    let read = student::read(&image, recognizer().references(&image).1);
    assert_eq!(
        read.weapon,
        Some(Some(student::Weapon {
            level: 60,
            stars: 5
        }))
    );
}

/// Every level sample (`levels.json`) reads its level, or nothing.
#[test]
fn every_level_sample_reads_right_or_unknown() {
    let recognizer = recognizer();
    let levels: Vec<LevelLabel> = serde_json::from_str(
        &std::fs::read_to_string(root().join("tests/fixtures/levels.json")).unwrap(),
    )
    .unwrap();
    let mut unknown = Vec::new();
    for label in &levels {
        let image = image::open(root().join("tests/fixtures").join(&label.image))
            .unwrap()
            .to_rgb8();
        // As Aoi reads it, scaled down to a width read at.
        let image = aoi::screen::normalize(&image).into_owned();
        match student::level(&image, recognizer.references(&image).1) {
            None => unknown.push(label.image.as_str()),
            Some(read) => assert_eq!(read, label.level, "{}", label.image),
        }
    }
    eprintln!(
        "{} of {} levels unknown: {unknown:?}",
        unknown.len(),
        levels.len()
    );
}

/// On the other tabs of the student screen, where a student is levelled up,
/// the name plate is read and nothing else (on a Full HD screen).
#[test]
fn the_level_up_tab_reads_the_name_plate() {
    let image = image::open(root().join("tests/fixtures/students/koyuki-pajama-levelup.png"))
        .unwrap()
        .to_rgb8();
    let image = crate::common::drawn_at(&image, 1920);
    let (id, read) = recognizer().read_student(&image).expect("a student screen");
    assert_eq!(id, Some(20056));
    assert_eq!(
        (read.level, read.rarity, read.bond),
        (Some(22), Some(3), Some(12))
    );
    assert_eq!(read.skills, [None; 4]);
    assert_eq!(read.weapon, None);
    assert_eq!(read.equipment, [None; 3]);
    assert_eq!(read.gear, None);
    assert_eq!(read.ability, [None; 3]);
}

/// A screen come dimmer or paler than it was drawn (a stream's colours off) reads its fields
/// right or not at all: a badge or a star whose colour is lost is not taken for none. Measured
/// on 2026-11-10 over these screens: dimmed to 0.8, 74 fields read wrong (an ability release
/// "0" for 25), paled to 0.75, 51 (a rarity 4 for 5), each for a colour not found.
#[test]
fn a_dim_or_pale_screen_reads_fields_right_or_not_at_all() {
    type Off = fn([f32; 3]) -> [f32; 3];
    fn paled(c: [f32; 3], share: f32) -> [f32; 3] {
        let luma = 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
        c.map(|v| luma + (v - luma) * share)
    }
    let ways: [(&str, Off); 4] = [
        ("dimmed to 0.8", |c| c.map(|v| v * 0.8)),
        ("dimmed to 0.7", |c| c.map(|v| v * 0.7)),
        ("paled to 0.75", |c| paled(c, 0.75)),
        ("paled to 0.5", |c| paled(c, 0.5)),
    ];
    let recognizer = recognizer();
    let wrong: Vec<String> = crate::common::each(&labels(), |label| {
        let drawn = drawn(&label.image);
        let mut wrong = Vec::new();
        for (way, off) in ways {
            let mut image = drawn.clone();
            for pixel in image.pixels_mut() {
                pixel.0 = off(pixel.0.map(f32::from)).map(|v| v.round().clamp(0.0, 255.0) as u8);
            }
            let image = aoi::screen::normalize(&image).into_owned();
            let read = fields(&student::read(&image, recognizer.references(&image).1));
            for ((name, got), (_, want)) in read.into_iter().zip(fields(&label.training())) {
                // A slot the label leaves out is not read for.
                if got.is_some() && want.is_some() && got != want {
                    wrong.push(format!(
                        "{way}: {} {name}: read {got:?}, is {want:?}",
                        label.image
                    ));
                }
            }
        }
        wrong
    })
    .concat();
    assert!(
        wrong.is_empty(),
        "{} wrong\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
