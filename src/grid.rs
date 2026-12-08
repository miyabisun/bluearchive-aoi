//! Finds the fully visible cards of the item list.
//!
//! The list draws its cards on a flat background colour. Rows of cards are
//! separated by horizontal gaps, and columns by gaps that lean with the cards'
//! shear. Sizes are measured from each frame, so any window size works.

use image::RgbImage;

const BACKGROUND: [u8; 3] = [196, 207, 212];
const BACKGROUND_TOLERANCE: u8 = 6;
/// Horizontal shift of card edges per pixel downwards (they lean right going up).
pub const SHEAR: f32 = 0.1875;
/// A row is a gap when this share of the panel width is background.
const GAP_ROW_SHARE: f32 = 0.85;
/// An edge row shorter than the card height by more than this is cut off.
const CUT_OFF_SLACK: u32 = 3;
/// Spans between gaps shorter than this are no row of cards.
const MIN_ROW: u32 = 20;
/// A card is about as wide as tall (170 by 164 px); a span wider than this
/// share of the card height is cards whose gaps did not show (a frame too
/// small), which is no card.
const WIDEST_CARD: f32 = 1.5;
/// The padding over a list's first row is taller than this share of the card
/// height (11 and 13 px over 165 px cards); a gap between rows is lower (7 px
/// at most).
const START_PADDING: f32 = 0.055;
/// Bounds on where the list viewport's top edge lies, as shares of the panel's
/// width (0.258 to 0.267 across 16:9, 4:3, 16:10, and 20:9): rows above
/// `VIEWPORT_TOP_MIN` belong to the top bar and sort header, and a gap starting
/// below `VIEWPORT_TOP_MAX` is an inter-row gap mid-scroll, never the list start.
const VIEWPORT_TOP_MIN: f32 = 0.20;
const VIEWPORT_TOP_MAX: f32 = 0.28;

/// A card, measured at its vertical centre where the shear has no effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    pub left: f32,
    pub width: f32,
    pub top: u32,
    pub height: u32,
}

impl Card {
    pub fn center_x(&self) -> f32 {
        self.left + self.width / 2.0
    }

    pub fn center_y(&self) -> f32 {
        self.top as f32 + self.height as f32 / 2.0
    }

    /// Horizontal offset of the card's edges at row `y` relative to its centre row.
    pub fn shift_at(&self, y: f32) -> f32 {
        -SHEAR * (y - self.center_y())
    }
}

#[inline]
fn is_bg_rgb(r: u8, g: u8, b: u8) -> bool {
    const SPAN: u8 = BACKGROUND_TOLERANCE * 2;
    (r.wrapping_sub(BACKGROUND[0] - BACKGROUND_TOLERANCE) <= SPAN)
        & (g.wrapping_sub(BACKGROUND[1] - BACKGROUND_TOLERANCE) <= SPAN)
        & (b.wrapping_sub(BACKGROUND[2] - BACKGROUND_TOLERANCE) <= SPAN)
}

#[inline]
fn is_colour(p: [u8; 3], colour: [u8; 3], tolerance: u8) -> bool {
    p[0].abs_diff(colour[0]) <= tolerance
        && p[1].abs_diff(colour[1]) <= tolerance
        && p[2].abs_diff(colour[2]) <= tolerance
}

/// The flat colour of the remaining-time badge ("16日") time-limited items wear.
const BADGE: [u8; 3] = [42, 64, 90];
const BADGE_TOLERANCE: u8 = 8;
/// A row through a badge is mostly badge over this share of the card width.
const BADGE_ROW_SHARE: f32 = 0.25;

/// The first row below the remaining-time badge over the card's top, when it
/// wears one. The badge hides the top of the icon.
pub fn badge_bottom(image: &RgbImage, card: &Card) -> Option<u32> {
    let height = card.height as f32;
    let first = (card.top as f32 - 0.1 * height).max(0.0) as u32;
    let last = ((card.top as f32 + 0.35 * height) as u32).min(image.height());
    let (raw, stride, img_w) = (image.as_raw(), image.width() as usize * 3, image.width());
    let need = BADGE_ROW_SHARE * card.width;
    (first..last)
        .rev()
        .find(|&y| {
            let shift = card.shift_at(y as f32);
            let from = (card.left + shift).max(0.0) as u32;
            let to = ((card.left + card.width + shift) as u32).min(img_w);
            if from >= to {
                return false;
            }
            let row = &raw
                [y as usize * stride + from as usize * 3..y as usize * stride + to as usize * 3];
            let mut badge = 0usize;
            for &[r, g, b] in row.as_chunks::<3>().0 {
                if is_colour([r, g, b], BADGE, BADGE_TOLERANCE) {
                    badge += 1;
                }
            }
            badge as f32 >= need
        })
        .map(|y| y + 3)
}

/// Horizontal stride used to pre-filter rows before running exact `longest_run`.
/// Any contiguous run of length `L` hits at least `L / RUN_STRIDE - 1` strided samples.
const RUN_STRIDE: usize = 16;

/// Whether row `y` can contain a background run of length at least `min_len`.
#[inline]
fn row_has_long_run(row: &[u8], width: usize, min_len: usize) -> bool {
    let min_hits = (min_len / RUN_STRIDE).saturating_sub(1);
    if min_hits == 0 {
        return true;
    }
    let step = RUN_STRIDE * 3;
    let mut hits = 0usize;
    let mut offset = 0usize;
    let limit = width * 3;
    while offset + 3 <= limit {
        if is_bg_rgb(row[offset], row[offset + 1], row[offset + 2]) {
            hits += 1;
            if hits >= min_hits {
                return true;
            }
        } else {
            hits = 0;
        }
        offset += step;
    }
    false
}

/// Longest horizontal run of background pixels in row slice `row`, as `(start, len)`.
fn longest_run_row(row: &[u8]) -> (u32, u32) {
    let (mut best, mut start, mut len) = ((0u32, 0u32), 0u32, 0u32);
    for (x, &[r, g, b]) in row.as_chunks::<3>().0.iter().enumerate() {
        if is_bg_rgb(r, g, b) {
            if len == 0 {
                start = x as u32;
            }
            len += 1;
            if len > best.1 {
                best = (start, len);
            }
        } else {
            len = 0;
        }
    }
    best
}

/// Spans `[start, end)` of consecutive `true` values.
fn spans(flags: &[bool]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, &f) in flags.iter().chain(std::iter::once(&false)).enumerate() {
        let i = u32::try_from(i).expect("a flag per pixel column or row, so the index fits in u32");
        match (f, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// The list panel: its background's horizontal extent, the top of its scrolling
/// viewport, the height of a card and whether the list's start shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub card_height: u32,
    pub shows_start: bool,
}

/// The panel's run of background shows in at least this many rows (its gaps
/// between the card rows are several rows high each).
const PANEL_ROWS: usize = 3;

/// The panel and its card rows `(top, bottom)`, when the frame shows the list.
fn layout(image: &RgbImage) -> Option<(Panel, Vec<(u32, u32)>)> {
    let (width, height) = image.dimensions();
    let stride = width as usize * 3;
    let raw = image.as_raw();
    let min_panel = width / 4;
    // Keep rows within the `alike` tolerance of `min_panel` so clustering matches exact scan.
    let probe_min = (min_panel as usize).saturating_sub(2);
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for y in 0..height as usize {
        let row = &raw[y * stride..(y + 1) * stride];
        if row_has_long_run(row, width as usize, probe_min) {
            let run = longest_run_row(row);
            if run.1 >= min_panel.saturating_sub(2) {
                runs.push(run);
            }
        }
    }
    // The panel's run, the longest that several rows share: a stray row of its
    // colour elsewhere is one row alone.
    let alike = |a: &(u32, u32), b: &(u32, u32)| a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2;
    let &(panel_left, panel_width) = runs
        .iter()
        .filter(|r| r.1 >= min_panel && runs.iter().filter(|o| alike(r, o)).count() >= PANEL_ROWS)
        .max_by_key(|r| r.1)?;
    let panel_right = panel_left + panel_width;

    // Exact early-exit threshold for `bg as f32 >= GAP_ROW_SHARE * panel_width as f32`.
    let threshold = GAP_ROW_SHARE * panel_width as f32;
    let mut min_bg = threshold as usize;
    while (min_bg as f32) < threshold {
        min_bg += 1;
    }
    let max_non_bg = (panel_width as usize).saturating_sub(min_bg);
    let left_byte = panel_left as usize * 3;
    let right_byte = panel_right as usize * 3;

    let mut gap_rows = vec![false; height as usize];
    let first_y = ((panel_width as f32 * VIEWPORT_TOP_MIN) as usize).min(height as usize);
    for (y, flag) in gap_rows.iter_mut().enumerate().skip(first_y) {
        let slice = &raw[y * stride + left_byte..y * stride + right_byte];
        let mut non_bg = 0usize;
        let mut is_gap = true;
        for &[r, g, b] in slice.as_chunks::<3>().0 {
            if !is_bg_rgb(r, g, b) {
                non_bg += 1;
                if non_bg > max_non_bg {
                    is_gap = false;
                    break;
                }
            }
        }
        *flag = is_gap;
    }
    let gaps = spans(&gap_rows);
    // Card rows lie between two gaps; the viewport edges count as gaps too. A badge
    // spilling into a gap splits it, leaving a sliver that is no row.
    let rows: Vec<(u32, u32)> = gaps
        .windows(2)
        .map(|w| (w[0].1, w[1].0))
        .filter(|(top, bottom)| bottom - top >= MIN_ROW)
        .collect();
    let [first, .., last] = rows.as_slice() else {
        return None;
    };
    // Only the rows at the viewport's edges can be cut off. Inner rows are whole, but
    // a badge can make one look a little taller or shorter, so their middle height is
    // the card height.
    let mut inner: Vec<u32> = rows[1..rows.len() - 1].iter().map(|(a, b)| b - a).collect();
    inner.sort_unstable();
    let card_height = inner
        .get(inner.len() / 2)
        .copied()
        .unwrap_or_else(|| (last.1 - last.0).max(first.1 - first.0));
    let panel = Panel {
        left: panel_left,
        right: panel_right,
        top: gaps[0].0,
        card_height,
        // The viewport's top gap lies at the viewport's top edge right over the first row
        // and is taller than any inter-row gap.
        shows_start: gaps[0].1 == first.0
            && (gaps[0].0 as f32) <= VIEWPORT_TOP_MAX * panel_width as f32
            && (gaps[0].1 - gaps[0].0) as f32 > START_PADDING * card_height as f32,
    };
    Some((panel, rows))
}

/// The list panel, when the frame shows one.
pub fn find_panel(image: &RgbImage) -> Option<Panel> {
    layout(image).map(|(panel, _)| panel)
}

/// Fully visible cards in reading order (rows top to bottom, left to right).
pub fn find_cards(image: &RgbImage) -> Vec<Card> {
    find(image).map_or_default(|(_, cards)| cards)
}

/// The farthest a card stands from the one it follows, across its row or down to the next,
/// of the card height: measured on 2026-11-12 over the lists' fixtures at 1500 to 2222 wide,
/// 1.10 to 1.16 across and 1.02 to 1.08 down. A card not cut between doubles it.
const NEXT: f32 = 1.5;
/// The farthest a row's first and last cards stand from the panel's ends, of the card height:
/// measured so, 0.19 to 0.24 from the left and 0.16 to 0.33 from the right. A card not cut at
/// a row's end adds a card's width (1.1).
const ROW_END: f32 = 0.6;

/// Whether each of `cards` (in reading order) stands right after the one before it in the
/// list: the next of its row, or the first of the next row after a row's last; and the first
/// of all, whether it is its row's first. Where one does not, a card between was not cut (a
/// run of cards too narrow to split, see `split_spans`), and the cards either side of it are
/// not side by side in the list.
pub fn follows(panel: &Panel, cards: &[Card]) -> Vec<bool> {
    let height = panel.card_height as f32;
    let first = |card: &Card| card.left - panel.left as f32 <= ROW_END * height;
    let last = |card: &Card| panel.right as f32 - (card.left + card.width) <= ROW_END * height;
    cards
        .iter()
        .enumerate()
        .map(|(i, card)| {
            let Some(before) = i.checked_sub(1).map(|i| &cards[i]) else {
                let at_start_row = !panel.shows_start
                    || card.top.saturating_sub(panel.top) as f32 <= ROW_END * height;
                return at_start_row && first(card);
            };
            if before.top == card.top {
                card.left - before.left <= NEXT * height
            } else {
                let down = card.top.saturating_sub(before.top) as f32;
                down <= NEXT * height && last(before) && first(card)
            }
        })
        .collect()
}

/// The list panel and its fully visible cards, when the frame shows the list.
pub fn find(image: &RgbImage) -> Option<(Panel, Vec<Card>)> {
    let (panel, rows) = layout(image)?;
    let height = panel.card_height;
    let panel_width = (panel.right - panel.left) as f32;
    let mut cards = Vec::new();
    for (i, &(top, bottom)) in rows.iter().enumerate() {
        // The first row can only be clipped by the viewport's top edge when its
        // upper gap lies at the viewport top (not at an interior inter-row gap).
        let top_edge =
            i == 0 && !panel.shows_start && (panel.top as f32) <= VIEWPORT_TOP_MAX * panel_width;
        let bottom_edge = i == rows.len() - 1;
        if (top_edge || bottom_edge) && bottom - top + CUT_OFF_SLACK < height {
            continue;
        }
        let top = (top + bottom).saturating_sub(height) / 2;
        cards.extend(cards_in_row(image, top, height, panel.left, panel.right));
    }
    Some((panel, cards))
}

fn cards_in_row(
    image: &RgbImage,
    top: u32,
    height: u32,
    panel_left: u32,
    panel_right: u32,
) -> Vec<Card> {
    let mid = top as f32 + height as f32 / 2.0;
    // The middle of the row avoids the rounded corners.
    let y_start = top + height / 5;
    let y_end = (top + height * 4 / 5).min(image.height());
    let panel_width = (panel_right - panel_left) as usize;
    let img_w = image.width() as i32;
    let stride = image.width() as usize * 3;
    let raw = image.as_raw();

    // Row-major strided scan keeps pixel reads sequential in L1 cache. Since SHEAR = 3/16
    // and mid is a half-integer, offset is an exact multiple of 1/32 in f32.
    let mut bg_counts = vec![0u32; panel_width];
    let mut sampled_rows = 0usize;
    for y in (y_start..y_end).step_by(2) {
        sampled_rows += 1;
        let offset = -SHEAR * (y as f32 - mid);
        let shift = offset.floor() as i32;
        let row = &raw[y as usize * stride..(y as usize + 1) * stride];
        let x_begin = (panel_left as i32).max(-shift);
        let x_finish = (panel_right as i32).min(img_w - shift);
        if x_begin >= x_finish {
            continue;
        }
        let dst_start = (x_begin - panel_left as i32) as usize;
        let src_start = (x_begin + shift) as usize * 3;
        let count = (x_finish - x_begin) as usize;
        let src = &row[src_start..src_start + count * 3];
        let dst = &mut bg_counts[dst_start..dst_start + count];
        for (slot, &[r, g, b]) in dst.iter_mut().zip(src.as_chunks::<3>().0) {
            *slot += u32::from(is_bg_rgb(r, g, b));
        }
    }

    let min_bg = (sampled_rows * 9).div_ceil(10) as u32;
    let card_columns: Vec<bool> = bg_counts.iter().map(|&bg| bg < min_bg).collect();
    let spans: Vec<(f32, f32)> = spans(&card_columns)
        .into_iter()
        .filter(|(a, b)| b - a >= height / 2)
        .map(|(a, b)| ((panel_left + a) as f32, (b - a) as f32))
        .collect();
    split_spans(&spans, height as f32)
        .into_iter()
        .map(|(left, width)| Card {
            left,
            width,
            top,
            height,
        })
        .collect()
}

/// A card's width for its height, and the gap between two (180 and 4 px by
/// 165), where no card of the row shows them.
const CARD_WIDTH: f32 = 180.0 / 165.0;
const CARD_GAP: f32 = 4.0 / 165.0;
/// How far a run of cards may be from a whole number of them, of a card's width.
const RUN_SLACK: f32 = 0.1;

/// The cards `(left, width)` of a row's `spans`: one card each, as wide as the
/// row's middle one at least, or several whose gaps did not show (too narrow
/// in a small frame), cut where they would be. A span no whole number of cards
/// wide is no card.
fn split_spans(spans: &[(f32, f32)], height: f32) -> Vec<(f32, f32)> {
    let single = |w: f32| w <= height * WIDEST_CARD;
    let mut widths: Vec<f32> = spans.iter().map(|s| s.1).filter(|&w| single(w)).collect();
    widths.sort_by(f32::total_cmp);
    let card = widths
        .get(widths.len() / 2)
        .copied()
        .unwrap_or(height * CARD_WIDTH);
    let gap = height * CARD_GAP;
    let mut cards = Vec::new();
    for &(left, width) in spans {
        // The selected card's blinking frame can hide its edges.
        if width < card {
            cards.push((left - (card - width) / 2.0, card));
            continue;
        }
        if single(width) {
            cards.push((left, width));
            continue;
        }
        let count = ((width + gap) / (card + gap)).round();
        if count >= 2.0 && (count * (card + gap) - gap - width).abs() <= card * RUN_SLACK {
            let each = (width - (count - 1.0) * gap) / count;
            cards.extend((0..count as u32).map(|i| (left + i as f32 * (each + gap), each)));
        }
    }
    cards
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> RgbImage {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        image::open(path).unwrap().to_rgb8()
    }

    fn check(name: &str, count: usize, height: u32, pitch: f32) {
        let cards = find_cards(&fixture(name));
        assert_eq!(cards.len(), count, "{name}: {cards:?}");
        for c in &cards {
            assert!(c.height.abs_diff(height) <= 2, "{name}: {c:?}");
        }
        for pair in cards.chunks(5) {
            for w in pair.windows(2) {
                let step = w[1].center_x() - w[0].center_x();
                assert!((step - pitch).abs() <= 3.0, "{name}: column pitch {step}");
            }
        }
    }

    /// The selected card's blinking frame hides its edges: on the tablet's
    /// 1920 stream it showed 147 of its 156 px. It is as wide as the others,
    /// about its middle.
    #[test]
    fn a_card_showing_narrower_is_as_wide_as_the_others() {
        let spans = [
            (1045.0, 156.0),
            (1204.0, 156.0),
            (1367.0, 147.0),
            (1521.0, 157.0),
            (1679.0, 157.0),
        ];
        let cards = split_spans(&spans, 143.0);
        assert_eq!(cards[2], (1362.5, 156.0));
        assert_eq!(cards[3], (1521.0, 157.0));
    }

    /// A row outside the panel can take the panel's colour across the screen
    /// for a pixel's height (the top bar's edge, scaled to 1500x844): the
    /// panel is the run of its colour many rows share.
    #[test]
    fn a_stray_row_of_the_panels_colour_is_no_panel() {
        use image::imageops::{FilterType, resize};
        let small = resize(
            &fixture("items-16x9-tech-notes.png"),
            1500,
            844,
            FilterType::Triangle,
        );
        assert_eq!(find_cards(&small).len(), 20);
    }

    /// Two rows of five cards as a window 1920 wide draws them, in reading order.
    fn two_rows() -> (Panel, Vec<Card>) {
        let panel = Panel {
            left: 1000,
            right: 1870,
            top: 200,
            card_height: 142,
            shows_start: false,
        };
        let cards = [230, 378]
            .into_iter()
            .flat_map(|top| {
                (0..5).map(move |column| Card {
                    left: 1030.0 + 159.0 * column as f32,
                    width: 155.0,
                    top,
                    height: 142,
                })
            })
            .collect();
        (panel, cards)
    }

    /// Each card stands right after the one before it: the next of its row, or the first of
    /// the next row after a row's last; the first of all at its row's start.
    #[test]
    fn whole_rows_follow_one_another() {
        let (panel, cards) = two_rows();
        assert_eq!(follows(&panel, &cards), [true; 10]);
    }

    /// Where a card was not cut, the card after it follows none: the next of the row, the
    /// first of the next row after a row cut short, the first of all in a row cut from its
    /// second card.
    #[test]
    fn a_card_after_one_not_cut_follows_none() {
        let (panel, cards) = two_rows();
        let without = |gone: usize| -> Vec<bool> {
            let mut left = cards.clone();
            left.remove(gone);
            follows(&panel, &left)
        };
        let all_but = |at: usize| -> Vec<bool> { (0..9).map(|i| i != at).collect() };
        assert_eq!(without(2), all_but(2), "the row's third");
        assert_eq!(without(4), all_but(4), "the first row's last");
        assert_eq!(without(5), all_but(5), "the second row's first");
        assert_eq!(without(0), all_but(0), "the first of all");
        // A row of cards between not found at all.
        let mut apart = cards.clone();
        for card in &mut apart[5..] {
            card.top += 148;
        }
        assert_eq!(follows(&panel, &apart), all_but_ten(5));
        // The first row of all not cut while the list's start shows: the second row's
        // first card does not follow the list's start.
        let start_panel = Panel {
            shows_start: true,
            ..panel
        };
        assert_eq!(follows(&start_panel, &cards), [true; 10]);
        assert!(!follows(&start_panel, &cards[5..])[0]);
    }

    fn all_but_ten(at: usize) -> Vec<bool> {
        (0..10).map(|i| i != at).collect()
    }

    /// The lists' fixtures are cut whole: every card follows the one before it.
    #[test]
    fn the_fixtures_cards_follow_one_another() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures: Vec<Fixture> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("labels.json")).unwrap())
                .unwrap();
        for fixture in fixtures {
            let image = fixture_image(&dir, &fixture.image);
            let (panel, cards) = find(&image).unwrap();
            let follows = follows(&panel, &cards);
            assert!(follows.iter().all(|f| *f), "{}: {follows:?}", fixture.image);
        }
    }

    #[test]
    fn finds_full_rows_in_16_by_9() {
        check("items-16x9-secretstone.png", 15, 164, 184.0);
    }

    #[test]
    fn finds_full_rows_in_4_by_3() {
        check("items-4x3-ooparts.png", 30, 133, 148.5);
    }

    /// A frame too small for the gaps between cards to show (scaled down to
    /// 1024 wide and back up) gives no card spanning several: reading one
    /// took minutes.
    #[test]
    fn cards_run_together_are_no_card() {
        use image::imageops::{FilterType, resize};
        let image = fixture("items-16x9-event-items.png");
        let small = resize(&image, 1024, 576, FilterType::Triangle);
        let blurred = resize(&small, 2222, 1250, FilterType::Nearest);
        for card in find_cards(&blurred) {
            assert!(card.width <= card.height as f32 * 1.5, "{card:?}");
        }
    }

    /// The smallest screen read (1500 wide, see `screen::too_small`) draws the
    /// gaps between cards narrower: every card is still found.
    #[test]
    fn a_small_frame_shows_every_card() {
        use image::imageops::{FilterType, resize};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures: Vec<Fixture> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("labels.json")).unwrap())
                .unwrap();
        let mut wrong = Vec::new();
        for fixture in fixtures {
            let image = fixture_image(&dir, &fixture.image);
            for height in [
                image.height() * 1500 / image.width(),
                (image.height() as f32 * 1500.0 / image.width() as f32).round() as u32,
            ] {
                let small = resize(&image, 1500, height, FilterType::Triangle);
                let found = find_cards(&small).len();
                if found != fixture.cells.len() {
                    wrong.push(format!(
                        "{} (1500x{height}): {found} of {}",
                        fixture.image,
                        fixture.cells.len()
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    #[test]
    fn a_tall_gap_below_the_viewport_top_is_not_the_list_start() {
        use image::Rgb;
        let mut img = RgbImage::from_pixel(1920, 1080, Rgb([240, 244, 248]));
        // Mid-scroll panel starting at y = 340 (well below the ~225 px viewport top)
        // with a 15 px gap over two whole 142 px card rows.
        for y in (340..355).chain(497..503).chain(645..651) {
            for x in 1000..1850 {
                img.put_pixel(x, y, Rgb(BACKGROUND));
            }
        }
        let panel = find_panel(&img).unwrap();
        assert!(!panel.shows_start, "{panel:?}");
    }

    #[test]
    fn tells_where_the_list_starts() {
        for (name, start) in [
            ("items-16x9-list-top.png", true),
            ("equipment-16x9-top.png", true),
            ("items-16x9-secretstone.png", false),
            ("items-4x3-ooparts.png", false),
            ("items-16x9-coins-materials.png", false),
            ("items-16x9-gifts-tickets.png", false),
            ("items-16x9-event-items.png", false),
            ("equipment-16x9-middle.png", false),
            ("equipment-16x9-end.png", false),
        ] {
            let panel = find_panel(&fixture(name)).unwrap();
            assert_eq!(panel.shows_start, start, "{name}");
        }
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        image: String,
        cells: Vec<Label>,
    }

    #[derive(serde::Deserialize)]
    struct Label {
        #[serde(default)]
        badge: bool,
    }

    #[test]
    fn finds_the_remaining_time_badges() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures: Vec<Fixture> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("labels.json")).unwrap())
                .unwrap();
        let mut wrong = Vec::new();
        for fixture in fixtures {
            let image = fixture_image(&dir, &fixture.image);
            for (i, (card, label)) in find_cards(&image).iter().zip(&fixture.cells).enumerate() {
                let found = badge_bottom(&image, card).is_some();
                if found != label.badge {
                    wrong.push(format!("{} cell {i}: badge {found}", fixture.image));
                }
            }
        }
        assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    }

    fn fixture_image(dir: &Path, name: &str) -> RgbImage {
        image::open(dir.join(name)).unwrap().to_rgb8()
    }
}
