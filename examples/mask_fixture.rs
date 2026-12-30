//! Keeps of a screenshot of the student screen only what Aoi reads (every area
//! of `student::areas`, and where the screen is told by its title and tab) with
//! room to spare, black elsewhere: a fixture then costs a fraction of the
//! screenshot. Refuses when what is kept reads otherwise than the screenshot.
//! `cargo run --release --example mask_fixture -- <screenshot.png> <fixture.png>`
//! With `level` after them it keeps the name plate's level alone, for a level
//! sample taken on any tab (`tests/fixtures/levels.json`); with `credit`, the
//! top bar's credits alone (`tests/fixtures/credits.json`); with `shop`, what
//! the shop screen is read from (`tests/fixtures/shops.json`); with `list`, the
//! item or equipment list's panel, read with the list the screen names
//! (`tests/fixtures/tablet.json`); with `name`, the name plate's name alone
//! (`tests/fixtures/names.json`); with `title`, the title at the top left, the
//! 任務 screen's campaign and the shop screen's menu (`tests/fixtures/titles.json`);
//! with `place`, the title and the chosen location's name at the top right of
//! the schedule, with `location`, that name alone (the title is the same at
//! every location), and with `room`, the first room's name on the card of its
//! dialog (`tests/fixtures/schedule.json`).

use std::path::Path;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};

use aoi::{
    Recognizer, bounty, campaign, commission, credit, grid, mission, schedule,
    screen::{self, Region},
    scrimmage, shop, student, title,
};

/// Room kept around each area, in units (see `screen::unit`).
const ROOM: f32 = 0.02;
/// Room kept around the schedule's areas: the map shows around them, which
/// costs more than their text to keep, and the black beyond comes no nearer to
/// them than a screen drawn 1500 wide blends (under two pixels at 2370).
const SCHEDULE_ROOM: f32 = 0.006;
/// Room kept around the title and the tab, in card heights (beyond the slack
/// the screen is searched with).
const SCREEN_ROOM: f32 = 0.5;

/// The rectangles kept of `image` (see the top), for `only` one part or none.
fn kept(image: &image::RgbImage, only: Option<&str>) -> Vec<(f32, f32, f32, f32)> {
    let w = image.width() as f32;
    let u = screen::unit(image.width(), image.height());
    if only == Some("list") {
        let panel = grid::find_panel(image).expect("no list panel");
        return vec![(
            panel.left as f32,
            panel.top as f32,
            panel.right as f32,
            image.height() as f32,
        )];
    }
    let areas = match only {
        Some("level") => vec![student::LEVEL],
        Some("name") => vec![student::NAME],
        Some("shop") => shop::areas(),
        Some("title") => [title::AREA, campaign::LABEL_AREA]
            .into_iter()
            .chain(campaign::TEXTS.iter().map(|t| campaign::text_area(t.to)))
            .chain(shop::areas())
            .collect(),
        Some("arena-shop") => std::iter::once(title::AREA)
            .chain(shop::arena_panel_areas())
            .collect(),
        Some("place") => vec![title::AREA, schedule::NAME_AREA],
        Some("location") => vec![schedule::NAME_AREA],
        Some("room") => vec![schedule::ROOM_AREA],
        Some("scrimmage") => scrimmage::areas(),
        Some("commission") => commission::areas(),
        Some("mission") => mission::areas(),
        Some("bounty") => bounty::areas(),
        Some("schedule") => schedule::list_areas(),
        Some("schedule-chosen") => schedule::chosen_areas(),
        Some("schedule-rooms") => schedule::rooms_dialog_areas(),
        Some(_) => vec![credit::NUMBER, credit::ICON],
        None => student::areas(),
    };
    let room = match only {
        Some("place" | "location" | "room" | "schedule-chosen" | "schedule-rooms") => {
            SCHEDULE_ROOM * u
        }
        _ => ROOM * u,
    };
    let mut kept: Vec<(f32, f32, f32, f32)> = areas
        .into_iter()
        .filter_map(|area| student::rect(image, area))
        .map(|(x0, y0, x1, y1)| {
            (
                x0 as f32 - room,
                y0 as f32 - room,
                x1 as f32 + room,
                y1 as f32 + room,
            )
        })
        .collect();
    if only == Some("shop") {
        // The cards read whole, each with a little room, and every card's bar,
        // which tells the screen a shop with none whole.
        let room = 0.005 * u;
        for bar in shop::bars(image) {
            kept.push((
                bar.left as f32 - room,
                bar.top as f32 - room,
                bar.right as f32 + room,
                bar.bottom as f32 + room,
            ));
            if let Some((x0, y0, x1, y1)) = shop::card_area(image, &bar) {
                kept.push((x0 - room, y0 - room, x1 + room, y1 + room));
            }
        }
    }
    let unit = screen::STUDENT_UNIT * u;
    let screens: &[Region] = if only.is_some() {
        &[]
    } else {
        &[screen::TITLE, screen::STUDENT_TAB]
    };
    for &Region {
        from_right,
        x,
        y,
        anchor,
    } in screens
    {
        let (x0, x1) = if from_right {
            (w - x.0 * unit, w - x.1 * unit)
        } else {
            (x.0 * unit, x.1 * unit)
        };
        let origin = anchor.origin(image.height(), u);
        let room = SCREEN_ROOM * unit;
        kept.push((
            x0 - room,
            origin + y.0 * unit - room,
            x1 + room,
            origin + y.1 * unit + room,
        ));
    }
    kept
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (from, to, only) = match &args[..] {
        [from, to] => (from, to, None),
        [from, to, only]
            if [
                "level",
                "credit",
                "shop",
                "list",
                "name",
                "title",
                "arena-shop",
                "place",
                "location",
                "room",
                "scrimmage",
                "commission",
                "mission",
                "bounty",
                "schedule",
                "schedule-chosen",
                "schedule-rooms",
            ]
            .contains(&only.as_str()) =>
        {
            (from, to, Some(only.as_str()))
        }
        _ => panic!(
            "usage: mask_fixture <screenshot.png> <fixture.png> [level|credit|shop|list|name|title|arena-shop|place|location|room|scrimmage|commission|mission|bounty|schedule|schedule-chosen|schedule-rooms]"
        ),
    };
    let image = image::open(from).expect("the image opens").to_rgb8();
    let kept = kept(&image, only);
    let masked = image::RgbImage::from_fn(image.width(), image.height(), |px, py| {
        let (fx, fy) = (px as f32, py as f32);
        if kept
            .iter()
            .any(|&(x0, y0, x1, y1)| fx >= x0 && fx < x1 && fy >= y0 && fy < y1)
        {
            *image.get_pixel(px, py)
        } else {
            image::Rgb([0, 0, 0])
        }
    });
    // Both read as Aoi reads them, scaled down to a width read at.
    let (image, read) = (
        screen::normalize(&image).into_owned(),
        screen::normalize(&masked).into_owned(),
    );
    if only == Some("title") {
        let (whole, part) = (title::ink(&image), title::ink(&read));
        assert!(whole.is_some(), "{from} shows no title");
        assert_eq!(whole, part, "{from} reads otherwise once masked");
        assert_eq!(
            campaign::label(&image),
            campaign::label(&read),
            "{from}'s label reads otherwise"
        );
        for t in &campaign::TEXTS {
            let (whole, part) = (campaign::text(&image, t.to), campaign::text(&read, t.to));
            assert_eq!(
                whole, part,
                "{from}'s campaign text reads otherwise once masked"
            );
        }
        assert_eq!(
            shop::menu_ink(&image),
            shop::menu_ink(&read),
            "{from}'s shop menu reads otherwise once masked"
        );
        return save(&masked, to);
    }
    if matches!(only, Some("place" | "location" | "room")) {
        schedule_reads_the_same(only, from, &image, &read);
        return save(&masked, to);
    }
    if only == Some("name") {
        let (whole, part) = (student::name::plate(&image), student::name::plate(&read));
        assert!(whole.is_some(), "{from} shows no name plate");
        assert_eq!(whole, part, "{from} reads otherwise once masked");
        return save(&masked, to);
    }
    verify_with_recognizer(only, from, &image, &read);
    save(&masked, to);
}

/// Verifies masked output against the full screenshot using `Recognizer` for modes that
/// require glyph/catalog assets.
fn verify_with_recognizer(
    only: Option<&str>,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let recognizer = Recognizer::load(&data).expect("the recognizer loads data/");
    match only {
        Some("level") => {
            // Masking keeps the size, so both are read with the same width's references.
            let fonts = recognizer.references(image).1;
            let (whole, part) = (student::level(image, fonts), student::level(read, fonts));
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("list") => {
            let (list, _, _) = recognizer.read_list(image).expect("no list");
            let (whole, part) = (recognizer.read(image, list), recognizer.read(read, list));
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("shop") => {
            let (whole, part) = (recognizer.read_shop(image), recognizer.read_shop(read));
            assert!(whole.is_some(), "{from} is no shop screen");
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("arena-shop") => {
            let (whole_title, part_title) = (title::ink(image), title::ink(read));
            assert!(whole_title.is_some(), "{from} shows no title");
            assert_eq!(whole_title, part_title, "{from} title reads otherwise");
            assert_eq!(
                shop::menu_ink(image),
                shop::menu_ink(read),
                "{from}'s shop menu reads otherwise once masked"
            );
            let (whole, part) = (
                recognizer.read_arena_shop_cards(image),
                recognizer.read_arena_shop_cards(read),
            );
            assert!(!whole.is_empty(), "{from} shows no arena shop cards");
            assert_eq!(whole, part, "{from} arena cards read otherwise once masked");
        }
        Some("credit") => {
            let (whole, part) = (
                recognizer.read_credits(image),
                recognizer.read_credits(read),
            );
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("scrimmage") => {
            let (whole, part) = (
                recognizer.read_scrimmage(image),
                recognizer.read_scrimmage(read),
            );
            assert!(whole.is_some(), "{from} is no scrimmage screen");
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("commission") => {
            let (whole, part) = (
                recognizer.read_commission(image),
                recognizer.read_commission(read),
            );
            assert!(whole.is_some(), "{from} is no commission screen");
            assert_eq!(whole, part, "{from} reads otherwise once masked");
            assert_eq!(
                title::ink(image),
                title::ink(read),
                "{from}'s title reads otherwise once masked"
            );
        }
        Some("mission") => {
            let (whole_title, part_title) = (title::ink(image), title::ink(read));
            assert!(whole_title.is_some(), "{from} shows no title");
            assert_eq!(whole_title, part_title, "{from} title reads otherwise");
            assert_eq!(
                campaign::label(image),
                campaign::label(read),
                "{from}'s campaign label reads otherwise"
            );
            for t in &campaign::TEXTS {
                assert_eq!(
                    campaign::text(image, t.to),
                    campaign::text(read, t.to),
                    "{from}'s campaign text reads otherwise"
                );
            }
            let (whole, part) = (
                recognizer.read_mission(image),
                recognizer.read_mission(read),
            );
            assert!(whole.is_some(), "{from} is no mission screen");
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
        Some("bounty") => verify_bounty(&recognizer, from, image, read),
        Some("schedule") => verify_schedule_list(&recognizer, from, image, read),
        Some("schedule-chosen") => verify_schedule_chosen(&recognizer, from, image, read),
        Some("schedule-rooms") => verify_schedule_rooms(&recognizer, from, image, read),
        _ => {
            let (whole, part) = (
                recognizer.read_student(image),
                recognizer.read_student(read),
            );
            assert!(whole.is_some(), "{from} is no student screen");
            assert_eq!(whole, part, "{from} reads otherwise once masked");
        }
    }
}

fn verify_bounty(
    recognizer: &Recognizer,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    let (whole_title, part_title) = (title::ink(image), title::ink(read));
    assert!(whole_title.is_some(), "{from} shows no title");
    assert_eq!(whole_title, part_title, "{from} title reads otherwise");
    let (whole_inks, part_inks) = (
        bounty::location_title_inks(image),
        bounty::location_title_inks(read),
    );
    assert!(
        !whole_inks.is_empty(),
        "{from} shows no bounty location cards"
    );
    assert_eq!(
        whole_inks, part_inks,
        "{from}'s bounty location titles read otherwise once masked"
    );
    if !recognizer.glyphs().index.bounties.is_empty() {
        let (whole, part) = (recognizer.read_bounty(image), recognizer.read_bounty(read));
        assert!(
            whole.is_some(),
            "{from} is no bounty location select screen"
        );
        assert_eq!(whole, part, "{from} reads otherwise once masked");
    }
}

fn verify_schedule_list(
    recognizer: &Recognizer,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    let (whole_title, part_title) = (title::ink(image), title::ink(read));
    assert!(whole_title.is_some(), "{from} shows no title");
    assert_eq!(whole_title, part_title, "{from} title reads otherwise");
    let (whole_inks, part_inks) = (
        schedule::list_name_inks(image),
        schedule::list_name_inks(read),
    );
    assert!(
        !whole_inks.is_empty(),
        "{from} shows no schedule location cards"
    );
    assert_eq!(
        whole_inks, part_inks,
        "{from}'s schedule location names read otherwise once masked"
    );
    let (whole, part) = (
        recognizer.read_schedule_list(image),
        recognizer.read_schedule_list(read),
    );
    assert!(
        whole.is_some(),
        "{from} is no schedule location select screen"
    );
    assert_eq!(whole, part, "{from} reads otherwise once masked");
}

fn verify_schedule_chosen(
    recognizer: &Recognizer,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    let (whole_title, part_title) = (title::ink(image), title::ink(read));
    assert!(whole_title.is_some(), "{from} shows no title");
    assert_eq!(whole_title, part_title, "{from}'s title reads otherwise");
    let (whole_name, part_name) = (schedule::name_ink(image), schedule::name_ink(read));
    assert!(whole_name.is_some(), "{from} names no schedule location");
    assert_eq!(
        whole_name, part_name,
        "{from}'s location name reads otherwise once masked"
    );
    let (whole, part) = (
        recognizer.read_schedule_chosen(image),
        recognizer.read_schedule_chosen(read),
    );
    assert!(
        whole.is_some(),
        "{from} is no schedule chosen location screen"
    );
    assert_eq!(whole, part, "{from} reads otherwise once masked");
}

fn verify_schedule_rooms(
    recognizer: &Recognizer,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    let (whole_ink, part_ink) = (schedule::room_ink(image), schedule::room_ink(read));
    assert!(whole_ink.is_some(), "{from} shows no schedule first room");
    assert_eq!(
        whole_ink, part_ink,
        "{from}'s first room reads otherwise once masked"
    );
    let (whole, part) = (
        recognizer.read_schedule_rooms(image),
        recognizer.read_schedule_rooms(read),
    );
    assert!(whole.is_some(), "{from} is no schedule rooms dialog");
    assert_eq!(whole, part, "{from} reads otherwise once masked");
}

/// Refuses a fixture of the schedule (`only`: `place`, `location` or `room`) whose letters
/// are cut otherwise from what is kept (`read`) than from the screenshot (`image`).
fn schedule_reads_the_same(
    only: Option<&str>,
    from: &str,
    image: &image::RgbImage,
    read: &image::RgbImage,
) {
    if only == Some("place") {
        let (whole, part) = (title::ink(image), title::ink(read));
        assert!(whole.is_some(), "{from} shows no title");
        assert_eq!(whole, part, "{from}'s title reads otherwise once masked");
    }
    let (whole, part) = if only == Some("room") {
        (schedule::room_ink(image), schedule::room_ink(read))
    } else {
        (schedule::name_ink(image), schedule::name_ink(read))
    };
    assert!(whole.is_some(), "{from} names nothing of the schedule");
    assert_eq!(whole, part, "{from} reads otherwise once masked");
}

/// Writes `image` with the best compression: a fixture is written once and kept for good.
fn save(image: &image::RgbImage, to: &str) {
    let file =
        std::io::BufWriter::new(std::fs::File::create(to).expect("the output file is created"));
    let png = PngEncoder::new_with_quality(file, CompressionType::Best, FilterType::Adaptive);
    image.write_with_encoder(png).expect("the PNG encodes");
}
