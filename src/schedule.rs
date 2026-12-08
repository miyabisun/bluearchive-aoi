//! The schedule's screens past its list of locations, which the title alone
//! does not tell apart: with a location chosen, the screen "スケジュールを選択"
//! writes the location's name after its rank at the top right, and its
//! "すべてのスケジュール" dialog, which dims the title and covers that name,
//! lists the location's rooms as cards, the first at its top left. Both are
//! read as words (see `glyph::word`), as the titles are, and tell the school
//! whose row the work tab's schedule marks (the user's 2026-11-23
//! 「この「ゲヘナ学園・中央区」を認識したらゲヘナ学園の行を黄色のborderで括る」
//! 「モーダルが表示されるので、左上の「ゲヘナ第一校舎」を認識する」).

use image::RgbImage;

use crate::{
    glyph::{
        bank::{Bank, Word},
        word::{self, Ink},
    },
    guide::{Area as RefArea, Viewport},
    screen::{self, Anchor},
    student::{self, Area},
    title,
};

/// The title of the schedule's list of locations, the name the work tab's
/// fold and the badge know the schedule by.
pub const TITLE: &str = "スケジュール";
/// The title once a location is chosen; no "?" button follows it (see
/// `title::OPEN`).
pub const CHOSEN: &str = "スケジュールを選択";

/// A location of the schedule: its name as the chosen screen writes it, the
/// first room its dialog lists (open to every account from the start; the
/// user's same request: 「新規ユーザーは時間を掛けて全ての場所をアンロックする
/// 必要があるため」), and the school whose BDs and tech notes its rooms give,
/// where they give one school's alone.
#[derive(Debug, PartialEq, Eq)]
pub struct Location {
    pub name: &'static str,
    pub room: &'static str,
    pub school: Option<&'static str>,
}

const fn location(name: &'static str, room: &'static str, school: &'static str) -> Location {
    Location {
        name,
        room,
        school: Some(school),
    }
}

const fn shared(name: &'static str, room: &'static str) -> Location {
    Location {
        name,
        room,
        school: None,
    }
}

/// The schedule's locations in the game's order, read off the user's game on
/// 2026-11-23 (every location at rank 12) and the same in SchaleDB's schedule
/// data of that day. The four without a school give choice boxes and a
/// school's goods at random among six (the user's 2026-11-23 「シャーレ・共通
/// エリアは6学園のランダムな選択ボックスがドロップする」).
pub const LOCATIONS: [Location; 12] = [
    shared("シャーレオフィス", "視聴覚室"),
    shared("シャーレ居住区", "自習室"),
    location("ゲヘナ学園・中央区", "ゲヘナ第一校舎", "ゲヘナ"),
    location("アビドス高等学校", "アビドス本館", "アビドス"),
    location(
        "ミレニアム・スタディーエリア",
        "ミレニアムタワー",
        "ミレニアム",
    ),
    location("トリニティ・スクエア", "トリニティ大聖堂", "トリニティ"),
    location(
        "レッドウィンター連邦学園",
        "レッドウィンター事務局",
        "レッドウィンター",
    ),
    location("百鬼夜行中心部", "百鬼夜行陰陽部本館", "百鬼夜行"),
    shared("D.U.シラトリ区", "ヴァルキューレ警察学校シラトリ支所"),
    location("山海経中央特区", "六和閣", "山海経"),
    shared("春葉原", "春葉原駅"),
    location(
        "ワイルドハント総合芸術地区",
        "ワイルドハント本館",
        "ワイルドハント",
    ),
];

/// The schools the schedule's locations give the goods of, in their order.
pub fn schools() -> impl Iterator<Item = &'static str> {
    LOCATIONS.iter().filter_map(|location| location.school)
}

/// Where a chosen location's rank and name are written, in units (see
/// `screen::unit`), from the right edge, kept to the top: inside the panel,
/// short of its dark edge, and above the bar under them ("MAX" at a location
/// of the highest rank). Measured on 2026-11-23 at 2370x1333 over the twelve
/// locations: the panel's edge ends at 0.504 and starts again at 0.035 from the
/// right; the rank's box from 0.486 to 0.371, 0.141 to 0.176 down; the names
/// from 0.363 at the nearest to 0.069 at the longest, 0.142 to 0.171 down (the
/// long ones in smaller letters); "MAX" from 0.182 down.
pub const NAME_AREA: Area = Area {
    from_right: true,
    x: (0.499, 0.0375),
    y: (0.1335, 0.1785),
    anchor: Anchor::Top,
};
/// The rank's box before the name: the first run of dark columns, at least
/// `BOX` wide, `BOX_TALL` tall and `BOX_FILL` dark (its letters white). Measured
/// so: "RANK12" 0.1155 wide, 0.036 tall and 0.74 dark, a digit about 0.019
/// wide, so a rank of one digit about 0.097; no letter of a name is wider than
/// 0.030. The name starts 0.008 to 0.016 after the box.
const BOX: f32 = 0.06;
const BOX_TALL: f32 = 0.025;
const BOX_FILL: f32 = 0.6;

/// Where the name of the first room is written on its card, in units, kept to
/// the middle (the dialog lies in the middle of the screen): right of the
/// level's circle, inside the card's white head. Measured on 2026-11-23 at
/// 2370x1333 over the twelve dialogs: the head white from 0.180 to 0.645 across
/// and 0.252 to 0.345 down, the circle's edge ending at 0.287; the names from
/// 0.301 to 0.614 across at the longest, a name of one line 0.284 to 0.311
/// down, one of two lines (D.U.シラトリ区's) 0.268 to 0.295 and 0.299 to 0.326.
pub const ROOM_AREA: Area = Area {
    from_right: false,
    x: (0.2941, 0.6392),
    y: (0.2573, 0.3391),
    anchor: Anchor::Middle,
};
/// A line of a room's name is at least this tall (a line 0.028, the gap
/// between two 0.004).
const LINE: f32 = 0.012;

/// Room kept beside a name's letters, short of the box before it.
const ROOM: f32 = 0.005;
/// Parts of the letters smaller than this share of the unit squared are specks.
const SPECK: f32 = 6.0 / (1250.0 * 1250.0);
/// A name's letters lie within this of the word's on the mean, as the
/// campaign's text is told (see `campaign`): the letters are cut at even
/// widths, and as the width changes a cut may take the edge of the letter
/// beside it. Measured on 2026-11-23 over the twenty-four screens drawn from
/// 1500 to 2370 wide by 10: a location's name within 18.7 of its own word on
/// the mean (one letter up to 75.9: ゲヘナ学園・中央区's, where a cut takes the
/// "・" or leaves it) and 44.4 or farther from another location's; a room's
/// within 19.4 of its own and 46.4 or farther from another's. Over 804
/// captures of other screens kept outside the repository, what the card's
/// area shows came no nearer a room than 50.4 (the 特別依頼 screen), and
/// nothing after a box at the top right was as wide for its height as a
/// location's name.
const MEAN: f32 = 30.0;

/// The dark letters on the light panel and the white card.
fn dark(c: [u8; 3]) -> bool {
    student::luminance(c) < 128.0
}

/// Which pixels of a rectangle are dark, row by row.
fn rows(image: &RgbImage, (x0, y0, x1, y1): (u32, u32, u32, u32)) -> Vec<Vec<bool>> {
    (y0..y1)
        .map(|y| (x0..x1).map(|x| dark(image.get_pixel(x, y).0)).collect())
        .collect()
}

/// The columns a location's name spans across `rows` (dark or not, each left
/// to right), after the rank's box: the first run of dark columns, when it is
/// at least `wide`, `tall` and `BOX_FILL` dark. The box is not looked for at a
/// fixed place, as a rank of one digit draws it narrower and the name nearer
/// (not seen: the user's locations are all of rank 12). `None` without the
/// box first or without letters after it.
pub fn after_box(rows: &[Vec<bool>], wide: usize, tall: usize) -> Option<(usize, usize)> {
    let width = rows.first()?.len();
    let runs = word::runs((0..width).map(|x| rows.iter().any(|row| row[x])));
    let &(first, last) = runs.first()?;
    let on = |row: &Vec<bool>| row[first..=last].iter().filter(|&&on| on).count();
    let dark: Vec<usize> = rows.iter().map(on).collect();
    let top = dark.iter().position(|&n| n > 0)?;
    let height = dark.iter().rposition(|&n| n > 0)? - top + 1;
    let size = (last - first + 1) * height;
    let filled = dark.iter().sum::<usize>() as f32 >= BOX_FILL * size as f32;
    if last - first + 1 < wide || height < tall || !filled {
        return None;
    }
    Some((runs.get(1)?.0, runs[runs.len() - 1].1))
}

/// The rows the first line of a text spans across `rows`: the first run of
/// dark rows at least `least` tall (a speck's rows are no line). A name too
/// long for a line is written on two, and is told by its first.
pub fn first_line(rows: &[Vec<bool>], least: usize) -> Option<(usize, usize)> {
    word::runs(rows.iter().map(|row| row.contains(&true)))
        .into_iter()
        .find(|&(top, bottom)| bottom - top + 1 >= least)
}

/// The letters of the chosen location's name, the rank's box before them left
/// out; `None` where the top right shows no box with letters after it.
pub fn name_ink(image: &RgbImage) -> Option<Ink> {
    let u = screen::unit(image.width(), image.height());
    let (x0, y0, x1, y1) = student::rect(image, NAME_AREA)?;
    let px = |units: f32| (units * u).round().max(1.0) as usize;
    let (first, last) = after_box(&rows(image, (x0, y0, x1, y1)), px(BOX), px(BOX_TALL))?;
    // Room for the letters short of the box and the area's end: what touches
    // them is the ground around.
    let room = (ROOM * u).round() as u32;
    let left = (x0 + first as u32).saturating_sub(room).max(x0);
    let right = (x0 + last as u32 + 1 + room).min(x1);
    let speck = (SPECK * u * u).round().max(1.0) as usize;
    let ink = Ink::parts(image, (left, y0, right, y1), dark, speck);
    ink.bounds().map(|_| ink)
}

/// The letters of the first line of the first room's name inside `rect` drawn at unit `u`.
fn room_ink_in(image: &RgbImage, (x0, y0, x1, y1): (u32, u32, u32, u32), u: f32) -> Option<Ink> {
    let least = (LINE * u).round().max(1.0) as usize;
    let (top, bottom) = first_line(&rows(image, (x0, y0, x1, y1)), least)?;
    // A row of ground above and below the line: what touches the edges is
    // left out, as the second line would be.
    let (top, bottom) = (y0 + top as u32, y0 + bottom as u32 + 1);
    if top == y0 || bottom == y1 {
        return None;
    }
    let speck = (SPECK * u * u).round().max(1.0) as usize;
    let ink = Ink::parts(image, (x0, top - 1, x1, bottom + 1), dark, speck);
    ink.bounds().map(|_| ink)
}

/// The letters of the first line of the first room's name on its card; `None`
/// where the area shows no line of letters clear of its edges.
pub fn room_ink(image: &RgbImage) -> Option<Ink> {
    let u = screen::unit(image.width(), image.height());
    let rect = student::rect(image, ROOM_AREA)?;
    room_ink_in(image, rect, u)
}

/// The location among `LOCATIONS` that `ink` is the word of among `words`
/// (the nearest, within `MEAN`), each word's id its place there.
fn told<'a>(
    ink: &Ink,
    words: impl IntoIterator<Item = &'a Word>,
    glyphs: &Bank,
) -> Option<&'static Location> {
    let none = std::collections::BTreeMap::new();
    let named = word::nearest(ink, words, &glyphs.tiles, &none, f32::INFINITY)?;
    let (mean, _) = word::compare(ink, named, &glyphs.tiles, &none)?;
    LOCATIONS
        .get(usize::try_from(named.id).ok()?)
        .filter(|_| mean <= MEAN)
}

/// The location the chosen screen names at its top right. Call it where the
/// title reads `CHOSEN`: the list of locations writes names there as well.
pub fn named(image: &RgbImage, glyphs: &Bank) -> Option<&'static Location> {
    told(&name_ink(image)?, &glyphs.index.locations, glyphs)
}

/// The location whose first room the dialog's top left card names.
pub fn first_room(image: &RgbImage, glyphs: &Bank) -> Option<&'static Location> {
    told(&room_ink(image)?, &glyphs.index.rooms, glyphs)
}

/// Like `first_room`, reading directly from a cropped `ROOM_AREA` ROI drawn at unit `u`.
pub fn first_room_in_crop(crop: &RgbImage, u: f32, glyphs: &Bank) -> Option<&'static Location> {
    let ink = room_ink_in(crop, (0, 0, crop.width(), crop.height()), u)?;
    told(&ink, &glyphs.index.rooms, glyphs)
}

/// Observed state of a スケジュール (Schedule) Location Select screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleSeen {
    /// Currently visible Location Select cards ordered top-to-bottom (`Anchor::Top`).
    pub cards: Vec<ScheduleCard>,
    /// Bottom edge of the right-hand scroll viewport in `Anchor::Top` 1920x1080 reference
    /// coordinates (`VIEWPORT_BOTTOM` on 16:9, expanded downward on taller 4:3 windows).
    pub viewport_bottom: f32,
}

/// One visible location card on the スケジュール Location Select screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleCard {
    /// Index into `LOCATIONS` (`0..12`).
    pub index: usize,
    /// Exact location name (e.g. `"ゲヘナ学園・中央区"`).
    pub name: &'static str,
    /// School whose BDs and tech notes this location drops, or `None` for shared areas.
    pub school: Option<&'static str>,
    /// Visible card rectangle `(left, top, right, bottom)` in 1920x1080 reference coordinates
    /// (`Anchor::Top`), clipped to the scroll viewport.
    pub area: RefArea,
}

/// Observed state of a スケジュールを選択 (chosen schedule location) map screen where the
/// bottom-right 「すべてのスケジュール」 button is visible and un-dimmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleChosenSeen {
    /// Index into `LOCATIONS` (`0..12`).
    pub location_index: usize,
    /// Exact location name (e.g. `"アビドス高等学校"`).
    pub location: &'static str,
    /// School whose BDs and tech notes this location drops, or `None` for shared areas.
    pub school: Option<&'static str>,
}

/// Bounding rectangle of the bottom-right 「すべてのスケジュール」 slanted cyan button on the
/// スケジュールを選択 screen in 1920x1080 reference coordinates (`Anchor::Bottom`). Measured on
/// 2026-12-07 live capture (`2354x1324`).
pub const ALL_SCHEDULES_BUTTON: RefArea = (1602.0, 951.0, 1894.0, 1043.0);

/// Pure cyan left and right margins inside the 「すべてのスケジュール」 button (`Anchor::Bottom`),
/// clear of both the centered Japanese label and the optional `[Enter]` PC keycap hint.
const ALL_SCHEDULES_BUTTON_LEFT: RefArea = (1615.0, 960.0, 1655.0, 1032.0);
const ALL_SCHEDULES_BUTTON_RIGHT: RefArea = (1845.0, 960.0, 1884.0, 1032.0);
const ALL_SCHEDULES_BUTTON_CYAN_MIN: f32 = 0.70;

/// Observed state of the 「すべてのスケジュール」 (All Schedules) room selection dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRoomsSeen {
    /// Index into `LOCATIONS` (`0..12`).
    pub location_index: usize,
    /// Exact location name (e.g. `"ゲヘナ学園・中央区"`).
    pub location: &'static str,
    /// School whose BDs and tech notes this location drops, or `None` for shared areas.
    pub school: Option<&'static str>,
    /// Presence of each of the 8 room card slots (`0..8`, left-to-right, top-to-bottom).
    /// Locations with 7 rooms (such as シャーレオフィス / シャーレ居住区) have `slots[7] == false`.
    pub slots: [bool; 8],
}

/// Horizontal `(left, right)` bounds of the 3 room card columns in the 「すべてのスケジュール」
/// dialog, in 1920x1080 reference coordinates (`Anchor::Middle`). Measured on 2026-12-07 (`2354x1324`).
pub const ROOM_CARD_COLS: [(f32, f32); 3] = [(194.0, 698.0), (711.0, 1215.0), (1227.0, 1731.0)];

/// Vertical `(top, bottom)` bounds of the 3 room card rows in the 「すべてのスケジュール」
/// dialog, in 1920x1080 reference coordinates (`Anchor::Middle`). Measured on 2026-12-07 (`2354x1324`).
pub const ROOM_CARD_ROWS: [(f32, f32); 3] = [(272.0, 484.0), (498.0, 710.0), (725.0, 937.0)];

/// Returns the 1920x1080 reference rectangle `(left, top, right, bottom)` (`Anchor::Middle`)
/// for room card `slot` (`0..8`, ordered left-to-right, top-to-bottom), or `None` for `slot >= 8`.
pub const fn room_card_area(slot: usize) -> Option<RefArea> {
    if slot >= 8 {
        return None;
    }
    let (left, right) = ROOM_CARD_COLS[slot % 3];
    let (top, bottom) = ROOM_CARD_ROWS[slot / 3];
    Some((left, top, right, bottom))
}

/// Bright white top bar of the 「すべてのスケジュール」 modal left of its heading (excludes
/// the `"保有チケット"` counter band below `y = 200`).
const DIALOG_TITLE_BG: RefArea = (300.0, 122.0, 650.0, 172.0);
const DIALOG_TITLE_BG_MIN: f32 = 0.70;
/// Vivid yellow underline directly beneath the `"すべてのスケジュール"` modal heading.
const DIALOG_YELLOW_BAR: RefArea = (738.0, 187.0, 1180.0, 192.0);
const DIALOG_YELLOW_BAR_MIN: f32 = 0.65;
/// Neutral grey luminance of the empty modal well behind room cards (`RGB ≈ (207, 207, 205)`).
const DIALOG_WELL_LUMA: f32 = 207.0;
const DIALOG_HEADER_NON_WELL_DELTA: f32 = 22.0;
const DIALOG_HEADER_NON_WELL_MIN: f32 = 0.70;
const DIALOG_SHADOW_LUMA_MAX: f32 = 155.0;
const DIALOG_SHADOW_DARK_MIN: f32 = 0.45;

/// Right-hand panel region kept by `mask_fixture` for schedule list fixtures (covers the
/// `Location Select` header band and the full scrollable location list).
pub const RIGHT_PANEL: Area = Area {
    from_right: false,
    x: (0.875, 1.770),
    y: (0.105, 0.975),
    anchor: Anchor::Top,
};

/// Left edge (`x`) of every Schedule Location Select card in 1920x1080 reference coordinates.
/// Measured on 2026-12-07 live capture (`2354x1324`).
pub const CARD_LEFT: f32 = 978.0;

/// Nominal right edge (`x`) of every Schedule Location Select card in 1920x1080 reference
/// coordinates.
pub const CARD_RIGHT_NOMINAL: f32 = 1850.0;

/// Vertical divider between the card's left map illustration (`978..1702`) and right `REWARD`
/// panel (`1702..1850`) in 1920x1080 reference coordinates.
pub const REWARD_DIVIDER_X: f32 = 1702.0;

/// Nominal unclipped height of a Schedule Location Select card in 1920x1080 reference
/// coordinates (`148..149 px` with `10.5..11.5 px` inter-card gaps).
pub const NOMINAL_CARD_H: f32 = 148.5;

/// Vertical clearance below a card's true top reserved for the `RANK` box and location name
/// (`dy = 12..52` measured on `2354x1324`). Overlays placed below this never cover the title.
pub const NAME_BAND_BOTTOM_DY: f32 = 54.0;

/// Scroll viewport vertical bounds inside the right panel (`Anchor::Top` top / `Anchor::Bottom`
/// bottom, 1920x1080 ref px).
pub const VIEWPORT_TOP: f32 = 204.0;
pub const VIEWPORT_BOTTOM: f32 = 1030.0;

/// Bright sky-white `Location Select` header strip above the scrollable card list.
const HEADER_BG: RefArea = (965.0, 120.0, 1855.0, 195.0);
const HEADER_BRIGHT_MIN: f32 = 0.55;
/// Blue italic `"Location Select"` header text region inside the right panel.
const HEADER_TITLE: RefArea = (980.0, 134.0, 1335.0, 184.0);
const HEADER_BLUE_MIN: f32 = 0.08;

/// Pure-white columns inside each card's `REWARD` section that span the full card height cleanly
/// without intersecting the `REWARD` text or reward icon.
const REWARD_LEFT_WHITE_X: (f32, f32) = (1707.0, 1715.0);
const REWARD_RIGHT_WHITE_X: (f32, f32) = (1833.0, 1844.0);

/// Horizontal search span for a card's `RANK` box + location name in 1920x1080 ref px.
const CARD_NAME_X: (f32, f32) = (986.0, 1696.0);
const CARD_NAME_DY_MIN: f32 = 8.0;
const CARD_NAME_DY_MAX: f32 = 55.0;
/// Maximum horizontal whitespace gap inside a location name before cutting off trailing
/// background map artwork (`・` gaps measure `14.7 px`; artwork starts `>= 93 px` past text).
const CARD_NAME_MAX_GAP_REF: f32 = 34.0;
/// Acceptable vertical inter-card gap in 1920x1080 ref px (nominal `10.5..11.5 px`).
const CARD_GAP_RANGE: (f32, f32) = (4.0, 22.0);
/// Slightly relaxed word distance ceiling for Location Select cards whose map artwork sits
/// behind the right half of the name band (chosen-screen bank words match within `~12..25`).
const LIST_MEAN_MAX: f32 = 34.0;

/// Screen areas inspected by schedule list recognition (used by fixture masking tools).
pub fn list_areas() -> Vec<Area> {
    vec![
        title::AREA,
        RIGHT_PANEL,
        Area {
            anchor: Anchor::Bottom,
            ..RIGHT_PANEL
        },
    ]
}

const fn ref_area_to_anchor(area: RefArea, anchor: Anchor) -> Area {
    Area {
        from_right: false,
        x: (area.0 / 1080.0, area.2 / 1080.0),
        y: (area.1 / 1080.0, area.3 / 1080.0),
        anchor,
    }
}

const fn ref_area_to_middle(area: RefArea) -> Area {
    ref_area_to_anchor(area, Anchor::Middle)
}

/// Screen areas inspected by スケジュールを選択 chosen-location recognition (used by fixture
/// masking tools; excludes player credits, AP, pyroxenes, ticket count, and student portraits).
pub fn chosen_areas() -> Vec<Area> {
    vec![
        title::AREA,
        NAME_AREA,
        ref_area_to_anchor(ALL_SCHEDULES_BUTTON_LEFT, Anchor::Bottom),
        ref_area_to_anchor(ALL_SCHEDULES_BUTTON_RIGHT, Anchor::Bottom),
    ]
}

#[inline]
fn is_all_schedules_cyan([r, g, b]: [u8; 3]) -> bool {
    b >= 200 && g >= 180 && r <= 155 && b > r + 60
}

fn has_all_schedules_button(image: &RgbImage, vp: &Viewport) -> bool {
    let Some(left_px) = ref_to_px(vp, ALL_SCHEDULES_BUTTON_LEFT, Anchor::Bottom) else {
        return false;
    };
    let Some(right_px) = ref_to_px(vp, ALL_SCHEDULES_BUTTON_RIGHT, Anchor::Bottom) else {
        return false;
    };
    area_share(image, left_px, is_all_schedules_cyan) >= ALL_SCHEDULES_BUTTON_CYAN_MIN
        && area_share(image, right_px, is_all_schedules_cyan) >= ALL_SCHEDULES_BUTTON_CYAN_MIN
}

/// Reads the スケジュールを選択 chosen-location overlay state when `location` has already been
/// identified from the top-right location name (`named`).
///
/// Returns `None` when the bottom-right 「すべてのスケジュール」 button is absent or dimmed
/// (for example, when a room confirmation modal or 「すべてのスケジュール」 dialog is open).
pub fn read_chosen_for_location(
    image: &RgbImage,
    location: &'static Location,
) -> Option<ScheduleChosenSeen> {
    let location_index = LOCATIONS.iter().position(|loc| loc.name == location.name)?;
    let vp = Viewport::new(image.width(), image.height())?;
    if !has_all_schedules_button(image, &vp) {
        return None;
    }
    Some(ScheduleChosenSeen {
        location_index,
        location: location.name,
        school: location.school,
    })
}

/// Reads the スケジュールを選択 chosen-location overlay state from a normalized frame whose
/// top-left title has already been verified as `"スケジュールを選択"`.
pub fn read_chosen_after_title(image: &RgbImage, glyphs: &Bank) -> Option<ScheduleChosenSeen> {
    let location = named(image, glyphs)?;
    read_chosen_for_location(image, location)
}

/// Reads the スケジュールを選択 chosen-location overlay state from a normalized frame, verifying
/// the `"スケジュールを選択"` title, top-right location name, and un-dimmed 「すべてのスケジュール」
/// button.
pub fn read_chosen(image: &RgbImage, glyphs: &Bank) -> Option<ScheduleChosenSeen> {
    if title::read_raw(image, glyphs) != Some(CHOSEN) {
        return None;
    }
    read_chosen_after_title(image, glyphs)
}

/// Header probe rectangle inside room card `slot` (`dy = 85..98`, `dx = 130..492`): lies below
/// both one-line and two-line room names and clear of the `Lv.6` circle.
const fn room_header_probe(card: RefArea) -> RefArea {
    (card.0 + 130.0, card.1 + 85.0, card.2 - 12.0, card.1 + 98.0)
}

/// Bottom drop-shadow probe strip directly beneath room card `slot`.
const fn room_shadow_probe(card: RefArea) -> RefArea {
    (card.0 + 40.0, card.3, card.2 - 40.0, card.3 + 3.5)
}

/// Screen areas inspected by 「すべてのスケジュール」 dialog recognition (used by fixture masking
/// tools; excludes player credits, AP, pyroxenes, ticket counter, room levels, and student bond
/// ranks).
pub fn rooms_dialog_areas() -> Vec<Area> {
    let mut areas = Vec::with_capacity(19);
    areas.push(ROOM_AREA);
    areas.push(ref_area_to_middle(DIALOG_TITLE_BG));
    areas.push(ref_area_to_middle(DIALOG_YELLOW_BAR));
    for slot in 0..8 {
        if let Some(card) = room_card_area(slot) {
            areas.push(ref_area_to_middle(room_header_probe(card)));
            areas.push(ref_area_to_middle(room_shadow_probe(card)));
        }
    }
    areas
}

#[inline]
fn is_dialog_yellow([r, g, b]: [u8; 3]) -> bool {
    r >= 225 && g >= 205 && b <= 145
}

#[inline]
fn is_dialog_non_well(c: [u8; 3]) -> bool {
    (student::luminance(c) - DIALOG_WELL_LUMA).abs() >= DIALOG_HEADER_NON_WELL_DELTA
}

#[inline]
fn is_dialog_shadow_dark(c: [u8; 3]) -> bool {
    student::luminance(c) < DIALOG_SHADOW_LUMA_MAX
}

fn has_rooms_dialog_header(image: &RgbImage, vp: &Viewport) -> bool {
    let Some(bg_px) = ref_to_px(vp, DIALOG_TITLE_BG, Anchor::Middle) else {
        return false;
    };
    let Some(yellow_px) = ref_to_px(vp, DIALOG_YELLOW_BAR, Anchor::Middle) else {
        return false;
    };
    area_share(image, bg_px, is_header_bright) >= DIALOG_TITLE_BG_MIN
        && area_share(image, yellow_px, is_dialog_yellow) >= DIALOG_YELLOW_BAR_MIN
}

/// Detects which of the 8 room card slots (`0..8`) are present in the 「すべてのスケジュール」
/// dialog. Accepts both bright unlocked cards and dimmed visited/locked cards while rejecting
/// empty modal background slots (such as slot 7 on 7-room locations).
fn detect_room_slots(image: &RgbImage, vp: &Viewport) -> [bool; 8] {
    std::array::from_fn(|slot| {
        let Some(card) = room_card_area(slot) else {
            return false;
        };
        let Some(hdr_px) = ref_to_px(vp, room_header_probe(card), Anchor::Middle) else {
            return false;
        };
        let Some(shadow_px) = ref_to_px(vp, room_shadow_probe(card), Anchor::Middle) else {
            return false;
        };
        area_share(image, hdr_px, is_dialog_non_well) >= DIALOG_HEADER_NON_WELL_MIN
            && area_share(image, shadow_px, is_dialog_shadow_dark) >= DIALOG_SHADOW_DARK_MIN
    })
}

/// Reads the 「すべてのスケジュール」 (All Schedules) room dialog when `location` has already
/// been identified from the top-left card's room name (`first_room` / `first_room_in_crop`).
///
/// Returns `None` when the dialog header is absent or dimmed (for example, by a room confirmation
/// sub-dialog) or when slot 0 is not detected.
pub fn read_rooms_dialog_for_location(
    image: &RgbImage,
    location: &'static Location,
) -> Option<ScheduleRoomsSeen> {
    let location_index = LOCATIONS.iter().position(|loc| loc.name == location.name)?;
    let vp = Viewport::new(image.width(), image.height())?;
    if !has_rooms_dialog_header(image, &vp) {
        return None;
    }
    let slots = detect_room_slots(image, &vp);
    if !slots[0] {
        return None;
    }
    Some(ScheduleRoomsSeen {
        location_index,
        location: location.name,
        school: location.school,
        slots,
    })
}

/// Reads the 「すべてのスケジュール」 (All Schedules) room dialog from a normalized frame,
/// verifying the top-left room name via OCR and the un-dimmed modal header and card slots.
pub fn read_rooms_dialog(image: &RgbImage, glyphs: &Bank) -> Option<ScheduleRoomsSeen> {
    let location = first_room(image, glyphs)?;
    read_rooms_dialog_for_location(image, location)
}

/// Reads the スケジュール Location Select screen from a normalized frame, first verifying that
/// the top-left title reads `"スケジュール"`.
pub fn read_list(image: &RgbImage, glyphs: &Bank) -> Option<ScheduleSeen> {
    if title::read_raw(image, glyphs) != Some(TITLE) {
        return None;
    }
    read_list_after_title(image, glyphs)
}

/// Reads the スケジュール Location Select screen from a normalized frame whose top-left title
/// has already been verified as `"スケジュール"`.
///
/// Returns `None` on dimmed modal dialogs (such as `チケット情報`), `"スケジュールを選択"`,
/// or any screen where fewer than 2 consecutive location cards can be verified via OCR.
pub fn read_list_after_title(image: &RgbImage, glyphs: &Bank) -> Option<ScheduleSeen> {
    if glyphs.index.locations.is_empty() {
        return None;
    }
    let vp = Viewport::new(image.width(), image.height())?;
    if !has_location_header(image, &vp) {
        return None;
    }

    let viewport_bottom = vp.bottom_ref_in_top(VIEWPORT_BOTTOM);
    let raw_cards = detect_card_strips(image, &vp, viewport_bottom);
    if raw_cards.is_empty() {
        return None;
    }

    let mut matched: Vec<Option<usize>> = Vec::with_capacity(raw_cards.len());
    for &area in &raw_cards {
        let ocr = extract_card_name_ink(image, &vp, area, viewport_bottom)
            .and_then(|ink| match_list_location(&ink, glyphs));
        matched.push(ocr);
    }

    resolve_cards(&raw_cards, &matched).map(|cards| ScheduleSeen {
        cards,
        viewport_bottom,
    })
}

/// Extracts `(card_area, name_ink)` for each detected schedule list card in `image` (used by
/// `examples/mask_fixture.rs` so masking verification shares the exact extraction path).
pub fn list_name_inks(image: &RgbImage) -> Vec<(RefArea, Ink)> {
    let Some(vp) = Viewport::new(image.width(), image.height()) else {
        return Vec::new();
    };
    if !has_location_header(image, &vp) {
        return Vec::new();
    }
    let viewport_bottom = vp.bottom_ref_in_top(VIEWPORT_BOTTOM);
    detect_card_strips(image, &vp, viewport_bottom)
        .into_iter()
        .filter_map(|area| {
            Some((
                area,
                extract_card_name_ink(image, &vp, area, viewport_bottom)?,
            ))
        })
        .collect()
}

/// Whether `c` is the bright neutral off-white card surface of a Schedule Location Select card.
#[inline]
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    r >= 220 && g >= 220 && b >= 220 && r.max(g).max(b) - r.min(g).min(b) <= 30
}

/// Whether `c` is the bright light-sky / off-white background of the Location Select header.
#[inline]
fn is_header_bright(c: [u8; 3]) -> bool {
    student::luminance(c) >= 195.0
}

/// Whether `c` is the saturated blue ink of the `"Location Select"` header heading.
#[inline]
fn is_header_blue([r, g, b]: [u8; 3]) -> bool {
    b >= 115 && r < 115 && b > r + 35 && g < 165
}

/// Dark navy-grey ink of a card's `RANK` box and location name (rejects lighter pastel map lines).
#[inline]
fn is_card_name_dark(c: [u8; 3]) -> bool {
    student::luminance(c) < 118.0
}

fn ref_to_px(vp: &Viewport, area: RefArea, anchor: Anchor) -> Option<(u32, u32, u32, u32)> {
    let (x0, y0, x1, y1) = vp.area(area, anchor);
    let ix0 = x0.round().clamp(0.0, vp.width as f32) as u32;
    let iy0 = y0.round().clamp(0.0, vp.height as f32) as u32;
    let ix1 = x1.round().clamp(0.0, vp.width as f32) as u32;
    let iy1 = y1.round().clamp(0.0, vp.height as f32) as u32;
    (ix0 < ix1 && iy0 < iy1).then_some((ix0, iy0, ix1, iy1))
}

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

fn has_location_header(image: &RgbImage, vp: &Viewport) -> bool {
    let Some(bg_px) = ref_to_px(vp, HEADER_BG, Anchor::Top) else {
        return false;
    };
    let Some(title_px) = ref_to_px(vp, HEADER_TITLE, Anchor::Top) else {
        return false;
    };
    area_share(image, bg_px, is_header_bright) >= HEADER_BRIGHT_MIN
        && area_share(image, title_px, is_header_blue) >= HEADER_BLUE_MIN
}

/// Scans the pure-white `REWARD` left margin inside the scroll viewport to locate all visible
/// Schedule Location Select cards ordered top-to-bottom.
fn detect_card_strips(image: &RgbImage, vp: &Viewport, viewport_bottom: f32) -> Vec<RefArea> {
    let Some((mx0, my0, mx1, my1)) = ref_to_px(
        vp,
        (
            REWARD_LEFT_WHITE_X.0,
            VIEWPORT_TOP,
            REWARD_LEFT_WHITE_X.1,
            viewport_bottom,
        ),
        Anchor::Top,
    ) else {
        return Vec::new();
    };
    let strip_w = (mx1 - mx0) as f32;
    let mut white_rows = Vec::with_capacity((my1 - my0) as usize);
    for y in my0..my1 {
        let mut hits = 0u32;
        for x in mx0..mx1 {
            if is_card_white(image.get_pixel(x, y).0) {
                hits += 1;
            }
        }
        white_rows.push(hits as f32 >= strip_w * 0.75);
    }

    let mut cards = Vec::new();
    for (run_top, run_bot) in word::runs(white_rows) {
        let py0 = my0 + run_top as u32;
        let py1 = my0 + run_bot as u32 + 1;
        let (_, top) = vp.unproject((0.0, py0 as f32), Anchor::Top);
        let (_, bottom) = vp.unproject((0.0, py1 as f32), Anchor::Top);
        let h = bottom - top;
        if !(20.0..=170.0).contains(&h) {
            continue;
        }
        // Confirm the far-right REWARD margin is also bright white card background (rejects
        // non-schedule panels and dimmed overlays).
        let right_margin = (
            REWARD_RIGHT_WHITE_X.0,
            top + 4.0,
            REWARD_RIGHT_WHITE_X.1,
            (bottom - 4.0).max(top + 5.0),
        );
        let Some(right_px) = ref_to_px(vp, right_margin, Anchor::Top) else {
            continue;
        };
        if area_share(image, right_px, is_card_white) < 0.70 {
            continue;
        }
        cards.push((CARD_LEFT, top, CARD_RIGHT_NOMINAL, bottom));
    }
    cards
}

/// Finds the horizontal span `(first, last)` of the location name immediately following the
/// `RANK` box, stopping before any wide gap (`> max_gap`) that separates the text from trailing
/// map artwork on the right side of the card.
pub fn card_name_after_box(
    rows: &[Vec<bool>],
    wide: usize,
    tall: usize,
    max_gap: usize,
) -> Option<(usize, usize)> {
    let width = rows.first()?.len();
    let runs = word::runs((0..width).map(|x| rows.iter().any(|row| row[x])));
    let &(box_first, box_last) = runs.first()?;
    let on = |row: &Vec<bool>| row[box_first..=box_last].iter().filter(|&&on| on).count();
    let dark: Vec<usize> = rows.iter().map(on).collect();
    let top = dark.iter().position(|&n| n > 0)?;
    let height = dark.iter().rposition(|&n| n > 0)? - top + 1;
    let size = (box_last - box_first + 1) * height;
    let filled = dark.iter().sum::<usize>() as f32 >= BOX_FILL * size as f32;
    if box_last - box_first + 1 < wide || height < tall || !filled {
        return None;
    }
    let &(name_first, mut name_last) = runs.get(1)?;
    for &(start, end) in runs.iter().skip(2) {
        if start.saturating_sub(name_last) > max_gap {
            break;
        }
        name_last = end;
    }
    Some((name_first, name_last))
}

/// Extracts the dark ink of a Location Select card's location name (right of its `RANK` box),
/// returning `None` if the top title band is clipped off or empty.
fn extract_card_name_ink(
    image: &RgbImage,
    vp: &Viewport,
    card: RefArea,
    viewport_bottom: f32,
) -> Option<Ink> {
    let (_, top, _, bottom) = card;
    let height = bottom - top;
    if height < 50.0 {
        return None;
    }
    let top_clipped = top <= VIEWPORT_TOP + 6.0 && bottom < viewport_bottom - 4.0;
    let true_top = if top_clipped {
        bottom - NOMINAL_CARD_H
    } else {
        top
    };
    if true_top + 12.0 < top {
        return None;
    }
    let y0 = (true_top + CARD_NAME_DY_MIN).max(top + 2.0);
    let y1 = (true_top + CARD_NAME_DY_MAX).min(bottom - 1.0);
    if y1 - y0 < 30.0 {
        return None;
    }
    let (x0, py0, x1, py1) = ref_to_px(vp, (CARD_NAME_X.0, y0, CARD_NAME_X.1, y1), Anchor::Top)?;
    let unit = vp.unit;
    let px = |units: f32| (units * unit).round().max(1.0) as usize;
    let max_gap = (CARD_NAME_MAX_GAP_REF * vp.scale).round().max(8.0) as usize;
    let grid: Vec<Vec<bool>> = (py0..py1)
        .map(|y| {
            (x0..x1)
                .map(|x| is_card_name_dark(image.get_pixel(x, y).0))
                .collect()
        })
        .collect();
    let (first, last) = card_name_after_box(&grid, px(BOX), px(BOX_TALL), max_gap)?;
    let room = (ROOM * unit).round() as u32;
    let left = (x0 + first as u32).saturating_sub(room).max(x0);
    let right = (x0 + last as u32 + 1 + room).min(x1);
    let speck = (SPECK * unit * unit).round().max(1.0) as usize;
    let ink = Ink::parts(image, (left, py0, right, py1), is_card_name_dark, speck);
    let (ink_left, ink_right, ink_top, ink_bottom) = ink.bounds()?;
    let bw = (ink_right - ink_left) as f32 / vp.scale;
    let bh = (ink_bottom - ink_top) as f32 / vp.scale;
    if !(18.0..=44.0).contains(&bh) || !(60.0..=540.0).contains(&bw) {
        return None;
    }
    Some(ink)
}

/// Matches a card's extracted location-name `ink` against `glyphs.index.locations`, returning
/// the index into `LOCATIONS` (`0..12`) when the nearest word lies within `LIST_MEAN_MAX`.
fn match_list_location(ink: &Ink, glyphs: &Bank) -> Option<usize> {
    let none = std::collections::BTreeMap::new();
    let named = word::nearest(
        ink,
        &glyphs.index.locations,
        &glyphs.tiles,
        &none,
        f32::INFINITY,
    )?;
    let (mean, _) = word::compare(ink, named, &glyphs.tiles, &none)?;
    let idx = usize::try_from(named.id).ok()?;
    (idx < LOCATIONS.len() && mean <= LIST_MEAN_MAX).then_some(idx)
}

/// Pure sequence validator: accepts screens with at least 2 OCR-verified location cards in
/// strictly increasing `LOCATIONS` order (`next_loc > prev_loc`) whose adjacent consecutive pairs
/// satisfy `CARD_GAP_RANGE`.
///
/// Using strict monotonic order (rather than requiring every card to be `prev + 1`) keeps
/// verification accurate even on accounts with locked middle locations or an isolated single-card
/// OCR miss, while still rejecting single-card false hits, reversed matches, and invalid gaps.
///
/// Deterministic recovery fills:
/// - One top-clipped card directly above the first verified card (`top <= VIEWPORT_TOP + 6.0`
///   with valid inter-card gap and `first_loc >= 1`) as `LOCATIONS[first_loc - 1]`.
/// - One isolated unOCR'd card strictly between two verified cards `(loc_a, loc_a + 2)` when both
///   adjacent gaps lie inside `CARD_GAP_RANGE` as `LOCATIONS[loc_a + 1]`.
fn resolve_cards(raw_cards: &[RefArea], ocr: &[Option<usize>]) -> Option<Vec<ScheduleCard>> {
    if raw_cards.len() != ocr.len() || raw_cards.len() < 2 {
        return None;
    }

    let verified: Vec<(usize, usize)> = ocr
        .iter()
        .enumerate()
        .filter_map(|(raw_i, &loc)| Some((raw_i, loc?)))
        .collect();
    if verified.len() < 2 {
        return None;
    }

    // Longest strictly increasing verified chain whose geometrically adjacent consecutive pairs
    // obey `CARD_GAP_RANGE` and whose vertical spacing never contradicts `loc_diff`.
    let n = verified.len();
    let mut best_len = vec![1usize; n];
    let mut prev_node = vec![None::<usize>; n];
    for i in 0..n {
        let (ri, li) = verified[i];
        for j in 0..i {
            let (rj, lj) = verified[j];
            if li <= lj {
                continue;
            }
            let raw_step = ri - rj;
            let loc_step = li - lj;
            // Two directly adjacent detected strips claiming consecutive locations must have a
            // normal inter-card gap (rejects false matches separated by non-card space).
            if raw_step == 1 && loc_step == 1 {
                let gap = raw_cards[ri].1 - raw_cards[rj].3;
                if !(CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap) {
                    continue;
                }
            }
            if best_len[j] + 1 > best_len[i] {
                best_len[i] = best_len[j] + 1;
                prev_node[i] = Some(j);
            }
        }
    }

    let (mut tail, &max_len) = best_len.iter().enumerate().max_by_key(|&(_, len)| len)?;
    if max_len < 2 {
        return None;
    }

    let mut chain = Vec::with_capacity(max_len);
    loop {
        chain.push(verified[tail]);
        let Some(prev) = prev_node[tail] else {
            break;
        };
        tail = prev;
    }
    chain.reverse();

    let mut resolved = Vec::with_capacity(chain.len() + 2);

    // Deterministically include one top-clipped predecessor directly above the first verified card.
    if let Some(&(first_raw, first_loc)) = chain.first()
        && first_raw == 1
        && ocr[0].is_none()
        && first_loc >= 1
    {
        let top_card = raw_cards[0];
        let gap = raw_cards[1].1 - top_card.3;
        let top_clipped = top_card.1 <= VIEWPORT_TOP + 6.0;
        if top_clipped && (CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap) {
            let loc = first_loc - 1;
            resolved.push(ScheduleCard {
                index: loc,
                name: LOCATIONS[loc].name,
                school: LOCATIONS[loc].school,
                area: top_card,
            });
        }
    }

    for (pos, &(raw_idx, loc)) in chain.iter().enumerate() {
        if pos > 0 {
            let (prev_raw, prev_loc) = chain[pos - 1];
            if raw_idx == prev_raw + 2 && loc == prev_loc + 2 {
                let mid_idx = prev_raw + 1;
                let gap_before = raw_cards[mid_idx].1 - raw_cards[prev_raw].3;
                let gap_after = raw_cards[raw_idx].1 - raw_cards[mid_idx].3;
                if (CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap_before)
                    && (CARD_GAP_RANGE.0..=CARD_GAP_RANGE.1).contains(&gap_after)
                {
                    let mid_loc = prev_loc + 1;
                    resolved.push(ScheduleCard {
                        index: mid_loc,
                        name: LOCATIONS[mid_loc].name,
                        school: LOCATIONS[mid_loc].school,
                        area: raw_cards[mid_idx],
                    });
                }
            }
        }
        resolved.push(ScheduleCard {
            index: loc,
            name: LOCATIONS[loc].name,
            school: LOCATIONS[loc].school,
            area: raw_cards[raw_idx],
        });
    }

    (!resolved.is_empty()).then_some(resolved)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{Rgb, imageops};

    use super::*;
    use crate::{Recognizer, screen};

    fn grid(rows: &[&str]) -> Vec<Vec<bool>> {
        rows.iter()
            .map(|row| row.chars().map(|c| c == '#').collect())
            .collect()
    }

    fn fixtures_dir() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
    }

    fn open_norm(rel: &str) -> RgbImage {
        let raw = image::open(fixtures_dir().join(rel))
            .unwrap_or_else(|e| panic!("fixture {rel} opens: {e}"))
            .to_rgb8();
        screen::normalize(&raw).into_owned()
    }

    /// Embeds a 16:9 image inside a taller surface (e.g. 4:3 `1280x960` / `1600x1200` /
    /// `1920x1440` or 16:10 `1920x1200`) with `Anchor::Top` placement (matching the real 4:3
    /// Location Select screen's top bar and top-anchored right panel).
    fn place_top_anchored(src_16x9: &RgbImage, target_w: u32, target_h: u32) -> RgbImage {
        let vp = Viewport::new(target_w, target_h).expect("valid target viewport");
        let drawn_w = ((vp.unit * (16.0 / 9.0)).round() as u32).min(target_w);
        let drawn_h = (vp.unit.round() as u32).min(target_h);
        let scaled = imageops::resize(src_16x9, drawn_w, drawn_h, imageops::FilterType::Triangle);
        let ox = (target_w - drawn_w) / 2;
        let mut canvas = RgbImage::from_pixel(target_w, target_h, Rgb([18, 28, 44]));
        for y in 0..drawn_h.min(target_h) {
            for x in 0..drawn_w {
                if ox + x < target_w {
                    canvas.put_pixel(ox + x, y, *scaled.get_pixel(x, y));
                }
            }
        }
        canvas
    }

    /// Embeds a 16:9 image inside a taller surface (4:3 or 16:10) matching Blue Archive's
    /// `Anchor::Top` top bar and `Anchor::Middle` modal dialog placement.
    fn place_on_canvas(src_16x9: &RgbImage, target_w: u32, target_h: u32) -> RgbImage {
        let vp = Viewport::new(target_w, target_h).expect("valid target viewport");
        let drawn_w = ((vp.unit * (16.0 / 9.0)).round() as u32).min(target_w);
        let drawn_h = (vp.unit.round() as u32).min(target_h);
        let scaled = imageops::resize(src_16x9, drawn_w, drawn_h, imageops::FilterType::Triangle);
        let ox = (target_w - drawn_w) / 2;
        let top_strip_h = (0.08 * vp.unit).round() as u32;
        let mid_oy = (target_h - drawn_h) / 2;
        let mut canvas = RgbImage::from_pixel(target_w, target_h, Rgb([18, 28, 44]));
        for y in 0..drawn_h {
            let dst_y = if y < top_strip_h { y } else { mid_oy + y };
            if dst_y < target_h {
                for x in 0..drawn_w {
                    if ox + x < target_w {
                        canvas.put_pixel(ox + x, dst_y, *scaled.get_pixel(x, y));
                    }
                }
            }
        }
        canvas
    }

    /// Shifts the Location Select scroll viewport upward by `shift_y` px on a 1920x1080 frame
    /// so the top card's `RANK` + name band scrolls above `VIEWPORT_TOP` while the remaining
    /// cards stay intact.
    fn shift_scroll_up_1080p(raw_fixture: &RgbImage, shift_y: u32) -> RgbImage {
        let base = imageops::resize(raw_fixture, 1920, 1080, imageops::FilterType::Triangle);
        let mut out = base.clone();
        let vp_top = 205u32;
        let vp_bot = 1028u32;
        for y in vp_top..vp_bot {
            let src_y = y + shift_y;
            for x in 974..1856 {
                if src_y < vp_bot {
                    out.put_pixel(x, y, *base.get_pixel(x, src_y));
                } else {
                    out.put_pixel(x, y, *base.get_pixel(x, 200));
                }
            }
        }
        out
    }

    #[test]
    fn a_location_s_name_is_what_follows_the_rank_s_box() {
        // The box (dark, its white letters holes in it), a gap, then the letters.
        let two_digits = grid(&[
            ".########..#..##.#.",
            ".#.##.#.#..#..#..#.",
            ".########..##.##.#.",
            ".########..#...#.#.",
        ]);
        assert_eq!(after_box(&two_digits, 5, 4), Some((11, 17)));
        // A rank of one digit: the box narrower, the name as far after it.
        let one_digit = grid(&[
            ".######..#..##.#.",
            ".#.##.#..#..#..#.",
            ".######..##.##.#.",
            ".######..#...#.#.",
        ]);
        assert_eq!(after_box(&one_digit, 5, 4), Some((9, 15)));
    }

    #[test]
    fn card_name_after_box_stops_before_trailing_map_artwork_gap() {
        // RANK box (cols 1..=8), gap, letters (cols 11..=17), wide gap (6 cols), map artwork (cols 24..=27).
        let with_art = grid(&[
            ".########..#..##.#......####.",
            ".#.##.#.#..#..#..#......#..#.",
            ".########..##.##.#......####.",
            ".########..#...#.#......####.",
        ]);
        assert_eq!(card_name_after_box(&with_art, 5, 4, 4), Some((11, 17)));
        // Internal dot/middot gap within max_gap stays included.
        assert_eq!(card_name_after_box(&with_art, 5, 4, 7), Some((11, 27)));
    }

    #[test]
    fn resolve_cards_accepts_consecutive_sequence_and_top_clipped_predecessor() {
        let cards = vec![
            (CARD_LEFT, 206.0, CARD_RIGHT_NOMINAL, 285.0),
            (CARD_LEFT, 296.0, CARD_RIGHT_NOMINAL, 444.5),
            (CARD_LEFT, 455.5, CARD_RIGHT_NOMINAL, 604.0),
            (CARD_LEFT, 615.0, CARD_RIGHT_NOMINAL, 763.5),
        ];
        let ocr = vec![None, Some(2), Some(3), Some(4)];
        let resolved = resolve_cards(&cards, &ocr).expect("valid scrolled sequence");
        let names: Vec<&str> = resolved.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            vec![
                "シャーレ居住区",
                "ゲヘナ学園・中央区",
                "アビドス高等学校",
                "ミレニアム・スタディーエリア",
            ]
        );
        assert_eq!(resolved[0].school, None);
        assert_eq!(resolved[1].school, Some("ゲヘナ"));
        assert_eq!(resolved[2].school, Some("アビドス"));
        assert_eq!(resolved[3].school, Some("ミレニアム"));
    }

    #[test]
    fn resolve_cards_handles_unlocked_subsets_and_isolated_middle_ocr_miss() {
        // Unlocked subset (locked location 6 omitted): 5 -> 7 -> 9 stays valid.
        let subset_cards = vec![
            (CARD_LEFT, 209.0, CARD_RIGHT_NOMINAL, 357.5),
            (CARD_LEFT, 368.5, CARD_RIGHT_NOMINAL, 517.0),
            (CARD_LEFT, 528.0, CARD_RIGHT_NOMINAL, 676.5),
        ];
        let subset = resolve_cards(&subset_cards, &[Some(5), Some(7), Some(9)])
            .expect("strictly increasing unlocked subset is accepted");
        let subset_names: Vec<&str> = subset.iter().map(|c| c.name).collect();
        assert_eq!(
            subset_names,
            vec!["トリニティ・スクエア", "百鬼夜行中心部", "山海経中央特区"]
        );

        // Isolated middle OCR miss between loc 6 and loc 8 recovers loc 7 deterministically.
        let five_cards = vec![
            (CARD_LEFT, 209.0, CARD_RIGHT_NOMINAL, 357.5),
            (CARD_LEFT, 368.5, CARD_RIGHT_NOMINAL, 517.0),
            (CARD_LEFT, 528.0, CARD_RIGHT_NOMINAL, 676.5),
            (CARD_LEFT, 687.5, CARD_RIGHT_NOMINAL, 836.0),
            (CARD_LEFT, 847.0, CARD_RIGHT_NOMINAL, 995.5),
        ];
        let recovered = resolve_cards(&five_cards, &[Some(5), Some(6), None, Some(8), Some(9)])
            .expect("isolated middle OCR miss recovers deterministically");
        let rec_ids: Vec<usize> = recovered.iter().map(|c| c.index).collect();
        assert_eq!(rec_ids, vec![5, 6, 7, 8, 9]);
    }

    #[test]
    fn resolve_cards_rejects_single_reversed_duplicate_or_wide_gap() {
        let cards = vec![
            (CARD_LEFT, 209.0, CARD_RIGHT_NOMINAL, 357.5),
            (CARD_LEFT, 368.5, CARD_RIGHT_NOMINAL, 517.0),
        ];
        assert_eq!(resolve_cards(&cards, &[Some(2), None]), None);
        assert_eq!(resolve_cards(&cards, &[Some(4), Some(2)]), None);
        assert_eq!(resolve_cards(&cards, &[Some(2), Some(2)]), None);
        let far = vec![
            (CARD_LEFT, 209.0, CARD_RIGHT_NOMINAL, 357.5),
            (CARD_LEFT, 410.0, CARD_RIGHT_NOMINAL, 558.5),
        ];
        assert_eq!(resolve_cards(&far, &[Some(2), Some(3)]), None);
    }

    #[test]
    fn real_schedule_fixture_detects_visible_locations_across_resolutions_and_aspects() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/schedule.png"))
            .expect("schedule fixture opens")
            .to_rgb8();
        let expected = vec![
            "シャーレオフィス",
            "シャーレ居住区",
            "ゲヘナ学園・中央区",
            "アビドス高等学校",
            "ミレニアム・スタディーエリア",
        ];

        for width in [2354u32, 2222, 2100, 1920, 1760, 1600, 1550, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h =
                    ((raw.height() as f32) * (width as f32 / raw.width() as f32)).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled);
            let seen = rec
                .read_schedule_list(&norm)
                .unwrap_or_else(|| panic!("schedule at width {width} must read"));
            let names: Vec<&str> = seen.cards.iter().map(|c| c.name).collect();
            assert_eq!(names, expected, "width {width} must read all 5 cards");
        }

        for (w, h) in [(1280, 960), (1600, 1200), (1920, 1200), (1920, 1440)] {
            let canvas = place_top_anchored(&raw, w, h);
            let norm = screen::normalize(&canvas);
            let seen = rec
                .read_schedule_list(&norm)
                .unwrap_or_else(|| panic!("schedule at {w}x{h} must read"));
            let names: Vec<&str> = seen.cards.iter().map(|c| c.name).collect();
            assert_eq!(names, expected, "{w}x{h} must read all 5 cards");
        }
    }

    #[test]
    fn scrolled_top_clipped_schedule_resolves_predecessor_and_rejects_dimmed_and_other_screens() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/schedule.png"))
            .expect("schedule fixture opens")
            .to_rgb8();

        // Scroll up by 60 px so シャーレオフィス's RANK/name band is clipped off at the top,
        // while its lower body (~92 px) remains visible above シャーレ居住区..ミレニアム.
        let scrolled = shift_scroll_up_1080p(&raw, 60);
        let seen = rec
            .read_schedule_list(&scrolled)
            .expect("top-clipped schedule scroll frame reads");
        let names: Vec<&str> = seen.cards.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            vec![
                "シャーレオフィス",
                "シャーレ居住区",
                "ゲヘナ学園・中央区",
                "アビドス高等学校",
                "ミレニアム・スタディーエリア",
            ]
        );

        // Dimmed modal over the schedule screen must return None.
        let mut dimmed = screen::normalize(&raw).into_owned();
        for px in dimmed.pixels_mut() {
            px.0 = px.0.map(|c| ((f32::from(c) * 0.35).round()) as u8);
        }
        assert_eq!(
            rec.read_schedule_list(&dimmed),
            None,
            "dimmed schedule modal must be rejected"
        );

        // Chosen-location screen, room dialogs, and sibling screens must never match.
        for rel in [
            "titles/schedule-chosen.png",
            "schedule/chosen-abydos.png",
            "schedule/rooms-gehenna.png",
            "schedule/rooms-dialog-gehenna.png",
            "titles/shimeitehai.png",
            "titles/gakuen-koryukai.png",
            "titles/tokubetsu.png",
            "titles/ninmu-normal.png",
            "other/home.png",
        ] {
            let norm = open_norm(rel);
            assert_eq!(
                rec.read_schedule_list(&norm),
                None,
                "non-schedule-list fixture {rel} must be rejected"
            );
        }
    }

    #[test]
    fn real_rooms_dialog_fixture_reads_across_resolutions_aspects_and_card_states() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("schedule/rooms-dialog-gehenna.png"))
            .expect("rooms dialog fixture opens")
            .to_rgb8();

        for width in [2354u32, 2222, 2100, 1920, 1760, 1600, 1550, 1500] {
            let scaled = if width == raw.width() {
                raw.clone()
            } else {
                let h =
                    ((raw.height() as f32) * (width as f32 / raw.width() as f32)).round() as u32;
                imageops::resize(&raw, width, h, imageops::FilterType::Triangle)
            };
            let norm = screen::normalize(&scaled);
            let seen = rec
                .read_schedule_rooms(&norm)
                .unwrap_or_else(|| panic!("rooms dialog at width {width} must read"));
            assert_eq!(seen.location, "ゲヘナ学園・中央区");
            assert_eq!(seen.school, Some("ゲヘナ"));
            assert_eq!(seen.slots, [true; 8], "width {width} detects all 8 cards");
        }

        for (w, h) in [(1600, 1200), (1920, 1200), (1920, 1440)] {
            let canvas = place_on_canvas(&raw, w, h);
            let norm = screen::normalize(&canvas);
            let seen = rec
                .read_schedule_rooms(&norm)
                .unwrap_or_else(|| panic!("rooms dialog at {w}x{h} must read"));
            assert_eq!(seen.school, Some("ゲヘナ"));
            assert_eq!(seen.slots, [true; 8], "{w}x{h} detects all 8 cards");
        }

        // Erasing card 8 (slot 7) to the modal well grey simulates 7-room locations (シャーレ等).
        let mut seven = screen::normalize(&raw).into_owned();
        let vp = Viewport::new(seven.width(), seven.height()).expect("valid viewport");
        let card8 = room_card_area(7).expect("slot 7 area");
        let (x0, y0, x1, y1) = ref_to_px(
            &vp,
            (card8.0 - 4.0, card8.1 - 4.0, card8.2 + 4.0, card8.3 + 8.0),
            Anchor::Middle,
        )
        .expect("valid card 8 px");
        for y in y0..y1 {
            for x in x0..x1 {
                seven.put_pixel(x, y, Rgb([207, 207, 205]));
            }
        }
        let seen_seven = rec
            .read_schedule_rooms(&seven)
            .expect("7-room dialog reads cleanly");
        assert_eq!(
            seen_seven.slots,
            [true, true, true, true, true, true, true, false],
            "absent 8th card is marked false"
        );

        // Dimming a single completed room card (slot 7) still keeps that card detected.
        let mut completed = screen::normalize(&raw).into_owned();
        for y in y0..y1 {
            for x in x0..x1 {
                let p = completed.get_pixel(x, y).0;
                completed.put_pixel(x, y, Rgb(p.map(|c| ((f32::from(c) * 0.52).round()) as u8)));
            }
        }
        let seen_completed = rec
            .read_schedule_rooms(&completed)
            .expect("dialog with a completed card reads cleanly");
        assert_eq!(
            seen_completed.slots, [true; 8],
            "dimmed completed room card remains detected"
        );

        // Dimming the whole screen (sub-dialog on top) must return None.
        let mut dimmed = screen::normalize(&raw).into_owned();
        for px in dimmed.pixels_mut() {
            px.0 = px.0.map(|c| ((f32::from(c) * 0.40).round()) as u8);
        }
        assert_eq!(
            rec.read_schedule_rooms(&dimmed),
            None,
            "dimmed rooms dialog must be rejected"
        );

        // Non-dialog screens must never match.
        for rel in [
            "titles/schedule.png",
            "titles/schedule-chosen.png",
            "schedule/chosen-abydos.png",
            "titles/shimeitehai.png",
            "titles/gakuen-koryukai.png",
            "other/home.png",
        ] {
            let norm = open_norm(rel);
            assert_eq!(
                rec.read_schedule_rooms(&norm),
                None,
                "non-dialog fixture {rel} must be rejected"
            );
        }
    }

    #[cfg(windows)]
    fn realistic_schools(rec: &Recognizer) -> Vec<crate::kinds::SchoolMaterials> {
        use crate::quantity::Count;
        let skeleton = rec.kinds(&[], &[]).schools;
        let mut held = std::collections::HashMap::new();
        let cycle = [
            Count::Exact(12),
            Count::Exact(45),
            Count::Exact(128),
            Count::Exact(0),
            Count::Exact(677),
            Count::Exact(1_420),
            Count::Thousands(12),
        ];
        let mut idx = 0usize;
        for sc in &skeleton {
            for cell in sc.bd.iter().chain(&sc.notes).flatten() {
                held.insert(cell.id, cycle[idx % cycle.len()]);
                idx += 1;
            }
        }
        let rows: Vec<crate::Row> = held
            .into_iter()
            .map(|(id, count)| crate::Row {
                id,
                name: String::new(),
                icon: String::new(),
                tier: None,
                count,
                rarity: None,
                eleph: false,
            })
            .collect();
        rec.kinds(&rows, &[]).schools
    }

    #[cfg(windows)]
    fn edge_case_schools(rec: &Recognizer) -> Vec<crate::kinds::SchoolMaterials> {
        use crate::quantity::Count;
        let mut schools = rec.kinds(&[], &[]).schools;
        let bd_pat: [Option<Count>; 3] = [None, Some(Count::Exact(0)), Some(Count::Exact(18))];
        let note_pat: [Option<Count>; 3] = [
            Some(Count::Exact(9_999)),
            Some(Count::Thousands(125)),
            Some(Count::Exact(12)),
        ];
        for (si, sc) in schools.iter_mut().enumerate() {
            for (k, t) in (1..4).enumerate() {
                if let Some(cell) = &mut sc.bd[t] {
                    cell.held = if si % 2 == 0 { bd_pat[k] } else { note_pat[k] };
                }
                if let Some(cell) = &mut sc.notes[t] {
                    cell.held = if si % 2 == 0 { note_pat[k] } else { bd_pat[k] };
                }
            }
        }
        schools
    }

    #[cfg(windows)]
    fn composite_windows(
        base: &RgbImage,
        marks: Vec<crate::guide::Mark>,
    ) -> crate::live::OverlayComposition {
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
        state.compositor().composite(base, &obs)
    }

    #[cfg(windows)]
    fn count_changed_ref_anchor(
        base: &RgbImage,
        comp: &RgbImage,
        area: RefArea,
        anchor: Anchor,
    ) -> usize {
        let vp = Viewport::new(base.width(), base.height()).expect("valid viewport");
        let (x0, y0, x1, y1) = ref_to_px(&vp, area, anchor).expect("valid area");
        let mut changed = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                if base.get_pixel(x, y) != comp.get_pixel(x, y) {
                    changed += 1;
                }
            }
        }
        changed
    }

    #[cfg(windows)]
    fn count_changed_ref(base: &RgbImage, comp: &RgbImage, area: RefArea) -> usize {
        count_changed_ref_anchor(base, comp, area, Anchor::Middle)
    }

    #[cfg(windows)]
    fn count_changed_top(base: &RgbImage, comp: &RgbImage, area: RefArea) -> usize {
        count_changed_ref_anchor(base, comp, area, Anchor::Top)
    }

    #[cfg(windows)]
    fn assert_headers_and_rewards_untouched(
        base: &RgbImage,
        comp: &RgbImage,
        cards: &[ScheduleCard],
        ctx: &str,
    ) {
        for card in cards {
            let name_band = (
                card.area.0 + 4.0,
                card.area.1 + 8.0,
                REWARD_DIVIDER_X - 4.0,
                card.area.1 + NAME_BAND_BOTTOM_DY - 2.0,
            );
            assert_eq!(
                count_changed_top(base, comp, name_band),
                0,
                "{ctx}: card {} RANK/name band must NEVER be overlapped",
                card.name
            );
            let reward_band = (
                REWARD_DIVIDER_X,
                card.area.1 + 2.0,
                card.area.2 - 2.0,
                card.area.3 - 2.0,
            );
            assert_eq!(
                count_changed_top(base, comp, reward_band),
                0,
                "{ctx}: card {} REWARD panel must NEVER be overlapped",
                card.name
            );
        }
    }

    #[cfg(windows)]
    fn maybe_dump_png(img: &RgbImage, name: &str) {
        if let Some(dir) = std::env::var_os("AOI_DUMP_SCHEDULE_PNG_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("dump dir creates");
            img.save(dir.join(name)).expect("schedule PNG saves");
        }
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_schedule_overlay_renders_school_cards_cleanly_across_resolutions_and_scroll() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("titles/schedule.png"))
            .expect("schedule fixture opens")
            .to_rgb8();
        let schools = realistic_schools(&rec);
        let edge_schools = edge_case_schools(&rec);

        let seen_top = rec
            .read_schedule_list(&screen::normalize(&raw))
            .expect("scroll top reads");
        let marks_top = crate::guide::for_schedule(&seen_top, &schools);
        assert_eq!(
            marks_top.len(),
            3,
            "2 shared cards skipped, 3 school cards emit StockTables"
        );
        let comp_top = composite_windows(&raw, marks_top);
        assert!(comp_top.overlay_active);
        // Shared cards (index 0, 1) must remain 100% untouched.
        for shared_card in &seen_top.cards[..2] {
            assert_eq!(
                count_changed_ref(&raw, &comp_top.image, shared_card.area),
                0,
                "shared card {} must stay untouched",
                shared_card.name
            );
        }
        // School cards (index 2, 3, 4) draw inside bottom-left without touching title or REWARD.
        for school_card in &seen_top.cards[2..] {
            let table_region = (
                school_card.area.0 + 6.0,
                school_card.area.3 - 70.0,
                1330.0,
                school_card.area.3 - 4.0,
            );
            assert!(count_changed_ref(&raw, &comp_top.image, table_region) > 4_000);
        }
        assert_headers_and_rewards_untouched(&raw, &comp_top.image, &seen_top.cards, "scroll_top");
        for pair in seen_top.cards.windows(2) {
            let (gy0, gy1) = (pair[0].area.3 + 2.0, pair[1].area.1 - 2.0);
            if gy1 > gy0 + 1.0 {
                assert_eq!(
                    count_changed_ref(
                        &raw,
                        &comp_top.image,
                        (CARD_LEFT, gy0, CARD_RIGHT_NOMINAL, gy1)
                    ),
                    0,
                    "inter-card gap must remain untouched"
                );
            }
        }
        maybe_dump_png(&comp_top.image, "schedule_scroll_top_2354x1324.png");

        // Edge counts (unread —, 0, 9,999, 125K) at 1920x1080.
        let base_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let seen_1080 = rec.read_schedule_list(&base_1080).expect("1080p reads");
        let comp_edge = composite_windows(
            &base_1080,
            crate::guide::for_schedule(&seen_1080, &edge_schools),
        );
        assert!(comp_edge.overlay_active);
        assert_headers_and_rewards_untouched(
            &base_1080,
            &comp_edge.image,
            &seen_1080.cards,
            "edge_counts",
        );
        maybe_dump_png(&comp_edge.image, "schedule_edge_counts_1920x1080.png");

        // 4:3 (1280x960 and 1600x1200) aspect ratios.
        for (w, h) in [(1280, 960), (1600, 1200)] {
            let canvas_4x3 = place_top_anchored(&raw, w, h);
            let seen_4x3 = rec
                .read_schedule_list(&screen::normalize(&canvas_4x3))
                .unwrap_or_else(|| panic!("4:3 {w}x{h} reads"));
            let aspect_comp =
                composite_windows(&canvas_4x3, crate::guide::for_schedule(&seen_4x3, &schools));
            assert!(aspect_comp.overlay_active);
            assert_headers_and_rewards_untouched(
                &canvas_4x3,
                &aspect_comp.image,
                &seen_4x3.cards,
                &format!("4x3_{w}x{h}"),
            );
            if w == 1600 {
                maybe_dump_png(&aspect_comp.image, "schedule_aspect_4x3_1600x1200.png");
            }
        }

        // 1280x720 small window.
        let small_720 = imageops::resize(&raw, 1280, 720, imageops::FilterType::Triangle);
        let hd_comp =
            composite_windows(&small_720, crate::guide::for_schedule(&seen_1080, &schools));
        assert!(hd_comp.overlay_active);
        assert_headers_and_rewards_untouched(&small_720, &hd_comp.image, &seen_1080.cards, "720p");
        maybe_dump_png(&hd_comp.image, "schedule_small_1280x720.png");

        // Chosen screen (スケジュールを選択) must never draw list overlays.
        let chosen = open_norm("titles/schedule-chosen.png");
        assert_eq!(rec.read_schedule_list(&chosen), None);
        let comp_chosen = composite_windows(&chosen, Vec::new());
        assert!(!comp_chosen.overlay_active);
        assert_eq!(comp_chosen.image, chosen);
        maybe_dump_png(&comp_chosen.image, "schedule_chosen_none.png");
    }

    #[cfg(windows)]
    fn realistic_skill_boxes(rec: &Recognizer) -> Vec<crate::kinds::SkillBoxes> {
        use crate::quantity::Count;
        let skeleton = rec.kinds(&[], &[]).skill_boxes;
        let mut rows = Vec::new();
        for (si, set) in skeleton.iter().enumerate() {
            for (ti, cell) in set.bd.iter().chain(&set.notes).enumerate() {
                if let Some(c) = cell {
                    rows.push(crate::Row {
                        id: c.id,
                        name: String::new(),
                        icon: String::new(),
                        tier: None,
                        count: Count::Exact(((si + 1) * 7 + ti * 5) as u32),
                        rarity: None,
                        eleph: false,
                    });
                }
            }
        }
        rec.kinds(&rows, &[]).skill_boxes
    }

    #[cfg(windows)]
    fn assert_room_titles_untouched(base: &RgbImage, comp: &RgbImage, slots: [bool; 8], ctx: &str) {
        for (slot, present) in slots.into_iter().enumerate() {
            if !present {
                continue;
            }
            let card = room_card_area(slot).expect("valid slot");
            // Lv.6 circle + room title band sits inside dy = 14..96, dx = 18..486.
            let title_band = (card.0 + 18.0, card.1 + 14.0, card.2 - 18.0, card.1 + 96.0);
            assert_eq!(
                count_changed_ref(base, comp, title_band),
                0,
                "{ctx}: slot {slot} room title and Lv badge must NEVER be overlapped"
            );
            // Left portrait zone for up to 3 students (dx = 22..346, dy = 112..196).
            let portrait_band = (card.0 + 22.0, card.1 + 112.0, card.0 + 346.0, card.3 - 16.0);
            assert_eq!(
                count_changed_ref(base, comp, portrait_band),
                0,
                "{ctx}: slot {slot} 3-student portrait zone must NEVER be overlapped"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_schedule_rooms_overlay_renders_grouped_tiers_and_seven_card_schale_cleanly() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base_path = std::env::var_os("AOI_SCHEDULE_ROOMS_LIVE_PNG")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .unwrap_or_else(|| fixtures_dir().join("schedule/rooms-dialog-gehenna.png"));
        let raw = image::open(&base_path)
            .expect("rooms dialog image opens")
            .to_rgb8();
        let schools = realistic_schools(&rec);
        let edge_schools = edge_case_schools(&rec);
        let skill_boxes = realistic_skill_boxes(&rec);

        let seen = rec
            .read_schedule_rooms(&screen::normalize(&raw))
            .expect("8-card Gehenna dialog reads");
        let marks = crate::guide::for_schedule_rooms(&seen, &schools, &skill_boxes);
        assert_eq!(
            marks.len(),
            10,
            "5 rarity frames + 5 single-tier StockTables"
        );
        let comp_8 = composite_windows(&raw, marks);
        assert!(comp_8.overlay_active);
        assert_room_titles_untouched(&raw, &comp_8.image, seen.slots, "gehenna_8");
        maybe_dump_png(&comp_8.image, "rooms_gehenna_8card_2354x1324.png");

        // 7-card Schale scenario (erase Card 8 to modal grey) at 1920x1080 with choice-box counts.
        let mut base_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let vp1080 = Viewport::new(1920, 1080).expect("1080p viewport");
        let card8 = room_card_area(7).expect("slot 7 area");
        let (erase_left, erase_top, erase_right, erase_bottom) = ref_to_px(
            &vp1080,
            (card8.0 - 4.0, card8.1 - 4.0, card8.2 + 4.0, card8.3 + 8.0),
            Anchor::Middle,
        )
        .expect("card 8 px");
        for y in erase_top..erase_bottom {
            for x in erase_left..erase_right {
                base_1080.put_pixel(x, y, Rgb([207, 207, 205]));
            }
        }
        let schale_seen = ScheduleRoomsSeen {
            location_index: 0,
            location: "シャーレオフィス",
            school: None,
            slots: [true, true, true, true, true, true, true, false],
        };
        let schale_marks = crate::guide::for_schedule_rooms(&schale_seen, &schools, &skill_boxes);
        let comp_schale = composite_windows(&base_1080, schale_marks);
        assert!(comp_schale.overlay_active);
        assert_room_titles_untouched(
            &base_1080,
            &comp_schale.image,
            schale_seen.slots,
            "schale_7",
        );
        // Empty Card 8 interior must remain completely untouched when Card 8 is absent.
        let card8_inner = (
            card8.0 + 16.0,
            card8.1 + 16.0,
            card8.2 - 16.0,
            card8.3 - 16.0,
        );
        assert_eq!(
            count_changed_ref(&base_1080, &comp_schale.image, card8_inner),
            0,
            "absent Card 8 must stay completely untouched on 7-card Schale"
        );
        maybe_dump_png(&comp_schale.image, "rooms_schale_7card_1920x1080.png");

        // Edge counts (—, 0, 9,999, 125K) on 8-card 1920x1080.
        let full_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let comp_edge = composite_windows(
            &full_1080,
            crate::guide::for_schedule_rooms(&seen, &edge_schools, &skill_boxes),
        );
        assert!(comp_edge.overlay_active);
        assert_room_titles_untouched(&full_1080, &comp_edge.image, seen.slots, "edge_1080");
        maybe_dump_png(&comp_edge.image, "rooms_edge_counts_1920x1080.png");

        // 4:3 (1600x1200) and small 1280x720.
        let canvas_4x3 = place_on_canvas(&raw, 1600, 1200);
        let aspect_comp = composite_windows(
            &canvas_4x3,
            crate::guide::for_schedule_rooms(&seen, &schools, &skill_boxes),
        );
        assert!(aspect_comp.overlay_active);
        assert_room_titles_untouched(&canvas_4x3, &aspect_comp.image, seen.slots, "4x3");
        maybe_dump_png(&aspect_comp.image, "rooms_aspect_4x3_1600x1200.png");

        let small_720 = imageops::resize(&raw, 1280, 720, imageops::FilterType::Triangle);
        let hd_comp = composite_windows(
            &small_720,
            crate::guide::for_schedule_rooms(&seen, &schools, &skill_boxes),
        );
        assert!(hd_comp.overlay_active);
        assert_room_titles_untouched(&small_720, &hd_comp.image, seen.slots, "720p");
        maybe_dump_png(&hd_comp.image, "rooms_small_1280x720.png");
    }

    #[test]
    fn read_chosen_recognizes_abydos_fixture_and_rejects_dimmed_or_other_screens() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let raw = image::open(fixtures_dir().join("schedule/chosen-abydos-overlay.png"))
            .expect("chosen abydos overlay fixture opens")
            .to_rgb8();
        let norm = screen::normalize(&raw);

        let seen = rec
            .read_schedule_chosen(&norm)
            .expect("chosen Abydos screen reads");
        assert_eq!(seen.location_index, 3);
        assert_eq!(seen.location, "アビドス高等学校");
        assert_eq!(seen.school, Some("アビドス"));

        // Dimming the screen (e.g. room confirmation or ticket modal) rejects immediately.
        let dimmed = RgbImage::from_fn(norm.width(), norm.height(), |x, y| {
            let [r, g, b] = norm.get_pixel(x, y).0;
            Rgb([
                (f32::from(r) * 0.55) as u8,
                (f32::from(g) * 0.55) as u8,
                (f32::from(b) * 0.55) as u8,
            ])
        });
        assert_eq!(
            rec.read_schedule_chosen_for_location(&dimmed, &LOCATIONS[3]),
            None,
            "dimmed modal over chosen screen must reject"
        );

        // Shared location passes through `school: None` cleanly when the button is un-dimmed.
        let shared = rec
            .read_schedule_chosen_for_location(&norm, &LOCATIONS[0])
            .expect("shared location reads when button present");
        assert_eq!(shared.location_index, 0);
        assert_eq!(shared.location, "シャーレオフィス");
        assert_eq!(shared.school, None);

        // Existing title-only chosen fixture (blacked-out bottom-right button) rejects cleanly.
        let no_btn = image::open(fixtures_dir().join("titles/schedule-chosen.png"))
            .expect("title-only chosen fixture opens")
            .to_rgb8();
        assert_eq!(
            rec.read_schedule_chosen(&screen::normalize(&no_btn)),
            None,
            "missing All Schedules button must reject"
        );

        // Location Select and All Schedules rooms dialog must not match chosen screen.
        let list_raw = image::open(fixtures_dir().join("titles/schedule.png"))
            .expect("schedule list opens")
            .to_rgb8();
        assert_eq!(
            rec.read_schedule_chosen(&screen::normalize(&list_raw)),
            None
        );

        let rooms_raw = image::open(fixtures_dir().join("schedule/rooms-dialog-gehenna.png"))
            .expect("rooms dialog opens")
            .to_rgb8();
        assert_eq!(
            rec.read_schedule_chosen(&screen::normalize(&rooms_raw)),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_schedule_chosen_overlay_renders_cleanly_beside_all_schedules_button() {
        let rec = Recognizer::embedded().expect("embedded recognizer loads");
        let base_path = std::env::var_os("AOI_SCHEDULE_CHOSEN_LIVE_PNG")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .unwrap_or_else(|| fixtures_dir().join("schedule/chosen-abydos-overlay.png"));
        let raw = image::open(&base_path)
            .expect("chosen schedule image opens")
            .to_rgb8();
        let schools = realistic_schools(&rec);
        let edge_schools = edge_case_schools(&rec);
        let skill_boxes = realistic_skill_boxes(&rec);

        let seen = rec
            .read_schedule_chosen(&screen::normalize(&raw))
            .expect("chosen Abydos screen reads");
        let marks = crate::guide::for_schedule_chosen(&seen, &schools, &skill_boxes);
        assert_eq!(marks.len(), 1);
        let comp = composite_windows(&raw, marks);
        assert!(comp.overlay_active);
        // The 「すべてのスケジュール」 button itself must NEVER be overlapped.
        assert_eq!(
            count_changed_ref_anchor(&raw, &comp.image, ALL_SCHEDULES_BUTTON, Anchor::Bottom),
            0,
            "All Schedules button must remain 100% untouched"
        );
        // The StockTable region directly left of the button must have rendered pixels.
        let table_band = (1214.0, 960.0, 1592.0, 1034.0);
        assert!(
            count_changed_ref_anchor(&raw, &comp.image, table_band, Anchor::Bottom) > 8_000,
            "4-tier StockTable must render clearly left of the All Schedules button"
        );
        maybe_dump_png(&comp.image, "chosen_abydos_2354x1324.png");

        // Shared location (シャーレオフィス) choice-box totals at 1920x1080.
        let full_1080 = imageops::resize(&raw, 1920, 1080, imageops::FilterType::Triangle);
        let schale_seen = ScheduleChosenSeen {
            location_index: 0,
            location: "シャーレオフィス",
            school: None,
        };
        let comp_schale = composite_windows(
            &full_1080,
            crate::guide::for_schedule_chosen(&schale_seen, &schools, &skill_boxes),
        );
        assert!(comp_schale.overlay_active);
        assert_eq!(
            count_changed_ref_anchor(
                &full_1080,
                &comp_schale.image,
                ALL_SCHEDULES_BUTTON,
                Anchor::Bottom
            ),
            0
        );
        maybe_dump_png(&comp_schale.image, "chosen_schale_boxes_1920x1080.png");

        // Edge counts (—, 0, 9,999, 125K) at 1920x1080.
        let comp_edge = composite_windows(
            &full_1080,
            crate::guide::for_schedule_chosen(&seen, &edge_schools, &skill_boxes),
        );
        assert!(comp_edge.overlay_active);
        assert_eq!(
            count_changed_ref_anchor(
                &full_1080,
                &comp_edge.image,
                ALL_SCHEDULES_BUTTON,
                Anchor::Bottom
            ),
            0
        );
        maybe_dump_png(&comp_edge.image, "chosen_edge_counts_1920x1080.png");

        // 4:3 (1600x1200) bottom-anchored layout and small 1280x720.
        let mut canvas_4x3 = RgbImage::from_pixel(1600, 1200, Rgb([28, 34, 44]));
        let scaled = imageops::resize(&raw, 1600, 900, imageops::FilterType::Triangle);
        imageops::overlay(&mut canvas_4x3, &scaled, 0, 300);
        let aspect_comp = composite_windows(
            &canvas_4x3,
            crate::guide::for_schedule_chosen(&seen, &schools, &skill_boxes),
        );
        assert!(aspect_comp.overlay_active);
        assert_eq!(
            count_changed_ref_anchor(
                &canvas_4x3,
                &aspect_comp.image,
                ALL_SCHEDULES_BUTTON,
                Anchor::Bottom
            ),
            0
        );
        maybe_dump_png(&aspect_comp.image, "chosen_aspect_4x3_1600x1200.png");

        let small_720 = imageops::resize(&raw, 1280, 720, imageops::FilterType::Triangle);
        let hd_comp = composite_windows(
            &small_720,
            crate::guide::for_schedule_chosen(&seen, &schools, &skill_boxes),
        );
        assert!(hd_comp.overlay_active);
        assert_eq!(
            count_changed_ref_anchor(
                &small_720,
                &hd_comp.image,
                ALL_SCHEDULES_BUTTON,
                Anchor::Bottom
            ),
            0
        );
        maybe_dump_png(&hd_comp.image, "chosen_small_1280x720.png");
    }

    #[test]
    fn no_name_is_told_without_the_box_before_it_or_after_it_alone() {
        // Letters alone, the first no box: too narrow, too low, or too light.
        let narrow = grid(&["..##..#..#.", "..##..####.", "..##..#..#."]);
        assert_eq!(after_box(&narrow, 5, 3), None);
        let low = grid(&["...........", ".#####..#..", "........#.."]);
        assert_eq!(after_box(&low, 5, 3), None);
        let light = grid(&[".#...#..#..", ".#...#..#..", ".#...#..#..", ".#####..#.."]);
        assert_eq!(after_box(&light, 5, 3), None);
        // The box alone, and nothing dark.
        assert_eq!(
            after_box(&grid(&[".#####...", ".#####...", ".#####..."]), 5, 3),
            None
        );
        assert_eq!(after_box(&grid(&["....", "...."]), 2, 2), None);
    }

    #[test]
    fn a_room_s_name_of_two_lines_is_read_by_its_first() {
        let two = grid(&[
            ".....", ".#.#.", ".###.", ".....", ".##..", ".#.#.", ".....",
        ]);
        assert_eq!(first_line(&two, 2), Some((1, 2)));
        let one = grid(&[".....", ".#.#.", ".###.", ".#.#.", "....."]);
        assert_eq!(first_line(&one, 2), Some((1, 3)));
        // A speck's row above the letters is no line.
        let speck = grid(&["..#..", ".....", ".#.#.", ".###.", "....."]);
        assert_eq!(first_line(&speck, 2), Some((2, 3)));
        assert_eq!(first_line(&grid(&["....", "...."]), 2), None);
    }
}
