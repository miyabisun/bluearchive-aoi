//! Pure guidance mark data structures and coordinate projection for Aoi's Windows game
//! window overlay.
//!
//! Screen-specific guide generators (shops, scrimmage, normal missions, commissions) emit
//! `Mark` values in a 1920x1080 reference coordinate space. `overlay` scales and renders
//! them onto any 16:9 or 4:3 client area using `Viewport` and `screen::Anchor`.

use std::collections::BTreeSet;

use crate::{
    List, Row,
    app::Snapshot,
    bounty::{self, BountySeen},
    commission::{CommissionScreen, CommissionSeen},
    kinds::{Enhancement, SchoolMaterials, SkillBoxes},
    mission::{self, MissionSeen, MissionTab},
    plan,
    schedule::{self, ScheduleChosenSeen, ScheduleRoomsSeen, ScheduleSeen},
    screen::{self, Anchor},
    scrimmage::{ScrimmageScreen, ScrimmageSeen},
    shop::{self, ShopRow, VisibleCard},
    strategy::{self, PlanShop, Reserve},
    view::{self, Tone},
    watch::{ListProgress, Place, StudentRow},
    work::{BountyRow, CommissionRow, Farm, HardCard, HeldCell, SchoolRow, SlotRow},
};

/// Reference canvas width (Full HD 16:9) used for all overlay coordinates.
pub const REF_WIDTH: f32 = 1920.0;
/// Reference canvas height (Full HD 16:9) used for all overlay coordinates.
pub const REF_HEIGHT: f32 = 1080.0;

/// Minimum surface dimensions accepted for overlay projection (rejects minimized 0x0 and
/// degenerate windows).
const MIN_WIDTH: u32 = 320;
const MIN_HEIGHT: u32 = 180;

/// Rectangular area in reference coordinates `(left, top, right, bottom)`.
pub type Area = (f32, f32, f32, f32);

/// Semantic colour role for Tactical HUD marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Primary recommendation (Blue Archive tactical cyan).
    Recommend,
    /// Immediate target / action highlight (vivid pink).
    Pick,
    /// Top-priority shortage or urgent alert (vivid red).
    Urgent,
    /// Caution or secondary highlight (vivid gold).
    Warn,
    /// Sufficient stock or completed state (vivid green).
    Good,
    /// Neutral informational accent (slate blue).
    Neutral,
    /// Rarity tier 1 / 初級 border accent (tactical grey).
    TierN,
    /// Rarity tier 2 / 中級 border accent (rarity blue).
    TierR,
    /// Rarity tier 3 / 上級 border accent (rarity yellow/gold).
    TierSr,
    /// Rarity tier 4 / 最上級 border accent (rarity purple).
    TierSsr,
}

/// Contour shape for framed marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Shape {
    /// 10-degree slanted rounded parallelogram matching Blue Archive cards and tabs.
    #[default]
    Slanted,
    /// Upright rounded rectangle for tiles, buttons, and vertical panels.
    Rounded,
}

/// Horizontal alignment of a plate relative to its anchor point `at.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Align {
    /// `at.0` is the left edge (adjusted for slant overhang so nothing bleeds left).
    #[default]
    Left,
    /// `at.0` is the horizontal center.
    Center,
    /// `at.0` is the right edge (adjusted for slant overhang so nothing bleeds right).
    Right,
}

/// Direction pointed by a tactical navigation arrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// One row inside a vertical Tactical HUD list panel (e.g. month-end shop reservations).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// Optional built-in icon name resolved via `crate::icon`.
    pub icon: Option<String>,
    /// Optional built-in coin icon name distinguishing currency on multi-coin shops.
    pub coin_icon: Option<String>,
    /// Primary label (e.g. item or student name).
    pub label: String,
    /// Optional right-aligned detail (e.g. "x5" or "残り3回").
    pub detail: Option<String>,
    /// Accent role for this row's left bar and detail text.
    pub role: Role,
    /// Whether this row represents a completed/purchased entry (greyed out with strikethrough).
    pub done: bool,
}

impl ListItem {
    /// Creates a row with `label` and `role`, without an icon, coin icon, or detail.
    pub fn new(label: impl Into<String>, role: Role) -> Self {
        Self {
            icon: None,
            coin_icon: None,
            label: label.into(),
            detail: None,
            role,
            done: false,
        }
    }

    /// Attaches a built-in icon name resolved via `crate::icon`.
    #[must_use]
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Attaches a built-in coin icon name resolved via `crate::icon`.
    #[must_use]
    pub fn with_coin_icon(mut self, icon: impl Into<String>) -> Self {
        self.coin_icon = Some(icon.into());
        self
    }

    /// Attaches a right-aligned detail string (e.g. count or remaining stock).
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Marks this row as completed/purchased so the overlay greys out and strikes through its label.
    #[must_use]
    pub fn with_done(mut self, done: bool) -> Self {
        self.done = done;
        self
    }
}

/// A single formatted count inside a `Mark::StockTable` cell with its semantic tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockValue {
    /// Formatted count text (`"1,234"`, `"51K"`, `"0"`, or `"—"` when unread).
    pub text: String,
    /// Semantic tone (`Urgent` = short < 1x, `Recommend` = fair < 2x, `Good` = enough >= 2x,
    /// `Neutral` = unread or no need).
    pub role: Role,
    /// Whether this count has never been read (rendered muted rather than urgent).
    pub unread: bool,
}

/// One rarity-tier cell inside a `StockRow`: either a single count (oopart) or a paired
/// `left / right` split (school BD / tech notes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StockCell {
    Empty,
    Single(StockValue),
    Pair {
        left: Option<StockValue>,
        right: Option<StockValue>,
    },
}

/// One row inside a `Mark::StockTable`: a leading built-in icon (top-tier oopart, school
/// emblem, BD, or tech note) followed by rarity-tier cells (`初級..最上級` for 4-tier bounties
/// or `中級..最上級` for 3-tier schedules).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockRow {
    /// Optional built-in icon name resolved via `crate::icon`.
    pub icon: Option<String>,
    /// Rarity-tier cells ordered from `tier_start` upward.
    pub tiers: Vec<StockCell>,
}

/// Reference row height, inter-row gap, and vertical padding of `Mark::StockTable` in 1920x1080
/// coordinates (shared between `guide` fit guards and `overlay` Direct2D layout).
pub const STOCK_TABLE_ROW_H: f32 = 24.0;
pub const STOCK_TABLE_ROW_GAP: f32 = 2.0;
pub const STOCK_TABLE_PAD_Y: f32 = 5.0;

/// Computes the exact height of a `Mark::StockTable` with `row_count` rows in 1920x1080
/// reference coordinates.
pub fn stock_table_ref_height(row_count: usize) -> f32 {
    if row_count == 0 {
        return 0.0;
    }
    STOCK_TABLE_PAD_Y * 2.0
        + (row_count as f32) * STOCK_TABLE_ROW_H
        + (row_count.saturating_sub(1) as f32) * STOCK_TABLE_ROW_GAP
}

/// Reference vertical metrics of `Mark::List` in 1920x1080 coordinates (shared between `guide`
/// bottom-aligned placement and `overlay` Direct2D layout).
pub const LIST_HEADER_H: f32 = 34.0;
pub const LIST_ROW_H: f32 = 30.0;
pub const LIST_PAD_BOTTOM: f32 = 6.0;

/// Computes the exact height of a `Mark::List` with `item_count` rows in 1920x1080 reference
/// coordinates.
pub fn list_ref_height(item_count: usize) -> f32 {
    LIST_HEADER_H + (item_count as f32) * LIST_ROW_H + LIST_PAD_BOTTOM
}

/// One cell inside a `CountColumn` of a `Mark::CountGrid`: an optional built-in icon paired
/// with a right-aligned semantic-colored `StockValue` (e.g. T10 equipment icon + `"4.5"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountEntry {
    /// Optional built-in icon name resolved via `crate::icon`.
    pub icon: Option<String>,
    /// Formatted count and semantic tone.
    pub value: StockValue,
}

/// One vertical column inside a `Mark::CountGrid` (e.g. T10 equipment slots now, plus a
/// sibling T11 column when higher tiers unlock).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountColumn {
    /// Optional compact column caption (e.g. `"T10 個分"` or `"T11"`).
    pub header: Option<String>,
    /// Row entries top-to-bottom (`None` leaves a blank slot to preserve category alignment).
    pub entries: Vec<Option<CountEntry>>,
}

/// Shared reference dimensions of `Mark::CountGrid` in 1920x1080 coordinates.
pub const COUNT_GRID_HEADER_H: f32 = 20.0;
pub const COUNT_GRID_HEADER_GAP: f32 = 3.0;
pub const COUNT_GRID_ROW_H: f32 = 28.0;
pub const COUNT_GRID_ROW_GAP: f32 = 2.0;
pub const COUNT_GRID_GROUP_GAP: f32 = 4.0;
pub const COUNT_GRID_PAD_Y: f32 = 5.0;
pub const COUNT_GRID_COL_W: f32 = 78.0;
pub const COUNT_GRID_COL_GAP: f32 = 10.0;
pub const COUNT_GRID_LEFT_CHROME: f32 = 12.0;
pub const COUNT_GRID_PAD_RIGHT: f32 = 8.0;

/// Computes the `(width, height)` of a `Mark::CountGrid` in 1920x1080 reference coordinates.
pub fn count_grid_ref_size(columns: &[CountColumn], group_size: usize) -> (f32, f32) {
    let col_count = columns.len();
    let row_count = columns.iter().map(|c| c.entries.len()).max().unwrap_or(0);
    if col_count == 0 || row_count == 0 {
        return (0.0, 0.0);
    }
    let width = COUNT_GRID_LEFT_CHROME
        + (col_count as f32) * COUNT_GRID_COL_W
        + (col_count.saturating_sub(1) as f32) * COUNT_GRID_COL_GAP
        + COUNT_GRID_PAD_RIGHT;
    let has_header = columns.iter().any(|c| c.header.is_some());
    let header_band = if has_header {
        COUNT_GRID_HEADER_H + COUNT_GRID_HEADER_GAP
    } else {
        0.0
    };
    let group_breaks = if group_size > 0 && row_count > group_size {
        (row_count - 1) / group_size
    } else {
        0
    };
    let height = COUNT_GRID_PAD_Y * 2.0
        + header_band
        + (row_count as f32) * COUNT_GRID_ROW_H
        + (row_count.saturating_sub(1) as f32) * COUNT_GRID_ROW_GAP
        + (group_breaks as f32) * COUNT_GRID_GROUP_GAP;
    (width, height)
}

/// Star tier badge drawn inside a `Mark::StudentGrid` tile as a 5-pointed star containing a
/// centered digit (or `?` when unread).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarBadge {
    /// Student star `★1..★4` (gold 5-pointed star with `1..=4` inside).
    Student(u8),
    /// Unique weapon star `固有1..固有4` (cyan 5-pointed star with `1..=4` inside).
    Weapon(u8),
    /// Unread student star (muted slate star with `?` inside).
    Unknown,
}

impl StarBadge {
    /// Converts a student's combined star value (`1..=4` student stars, `5..=8` unique weapon
    /// stars, `None` unread) into a `StarBadge` via `view::star_marks`.
    pub fn from_star(star: Option<u8>) -> Self {
        let Some(star) = star.filter(|&s| s > 0) else {
            return Self::Unknown;
        };
        let marks = view::star_marks(star);
        match marks.kind {
            view::StarKind::Student => Self::Student(marks.places.end),
            view::StarKind::Weapon => Self::Weapon(marks.places.end),
        }
    }
}

/// One compact student portrait tile inside a `Mark::StudentGrid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudentTile {
    /// Built-in eleph/portrait icon name resolved via `crate::icon`.
    pub icon: Option<String>,
    /// Short student name rendered centered inside the portrait slot only if `icon` is missing.
    pub fallback_label: String,
    /// Star or unique weapon star badge (`★1..4`, `固有1..4`, or `?`).
    pub star: StarBadge,
    /// Compact held eleph count text (e.g. `"32"`, `"136"`, `"1,234"`, or `"?"`).
    pub count: String,
    /// Whether the held count has never been read (`"?"`, rendered muted).
    pub count_unread: bool,
    /// Whether this student has reached `固有4` (rendered as completed).
    pub done: bool,
}

/// Shared reference dimensions of `Mark::StudentGrid` in 1920x1080 coordinates.
pub const STUDENT_GRID_HEADER_H: f32 = 20.0;
pub const STUDENT_GRID_HEADER_GAP: f32 = 3.0;
pub const STUDENT_GRID_TILE_W: f32 = 78.0;
pub const STUDENT_GRID_TILE_H: f32 = 86.0;
pub const STUDENT_GRID_COL_GAP: f32 = 4.0;
pub const STUDENT_GRID_ROW_GAP: f32 = 4.0;
pub const STUDENT_GRID_PAD_Y: f32 = 5.0;
pub const STUDENT_GRID_LEFT_CHROME: f32 = 12.0;
pub const STUDENT_GRID_PAD_RIGHT: f32 = 8.0;
/// Minimum panel width when a header title is present so 1-column grids never clip the title.
pub const STUDENT_GRID_MIN_TITLE_W: f32 = 140.0;

/// Computes the `(width, height)` of a `Mark::StudentGrid` in 1920x1080 reference coordinates.
pub fn student_grid_ref_size(columns: usize, tile_count: usize, has_header: bool) -> (f32, f32) {
    if columns == 0 || tile_count == 0 {
        return (0.0, 0.0);
    }
    let cols = columns.min(tile_count);
    let rows = tile_count.div_ceil(cols);
    let raw_width = STUDENT_GRID_LEFT_CHROME
        + (cols as f32) * STUDENT_GRID_TILE_W
        + (cols.saturating_sub(1) as f32) * STUDENT_GRID_COL_GAP
        + STUDENT_GRID_PAD_RIGHT;
    let width = if has_header {
        raw_width.max(STUDENT_GRID_MIN_TITLE_W)
    } else {
        raw_width
    };
    let header_band = if has_header {
        STUDENT_GRID_HEADER_H + STUDENT_GRID_HEADER_GAP
    } else {
        0.0
    };
    let height = STUDENT_GRID_PAD_Y * 2.0
        + header_band
        + (rows as f32) * STUDENT_GRID_TILE_H
        + (rows.saturating_sub(1) as f32) * STUDENT_GRID_ROW_GAP;
    (width, height)
}

/// Reference height of a `Mark::ElephBadge` pill in 1920x1080 coordinates (shared between
/// `guide` placement and `overlay` Direct2D layout).
pub const ELEPH_BADGE_HEIGHT: f32 = 28.0;
/// Vertical offset from a shop card's `icon_area.1` to the center of its `Mark::ElephBadge`,
/// placing the 28 px pill at `[icon_area.1 - 18, icon_area.1 + 10]` below 2-line card titles
/// and above the student's portrait face, `x1`, and navy purchase bar.
const ELEPH_BADGE_CENTER_Y_OFFSET: f32 = -4.0;
/// Horizontal inset keeping each `Mark::ElephBadge` strictly inside its shop card's edges.
const ELEPH_BADGE_MARGIN_X: f32 = 8.0;

/// Pure data description of one Tactical HUD overlay mark in 1920x1080 reference coordinates.
#[derive(Debug, Clone, PartialEq)]
pub enum Mark {
    /// Glowing Tactical HUD highlight frame (transparent interior) with an optional rank
    /// badge (`#1`, `#2`, `#3`) or short corner tag.
    Frame {
        area: Area,
        shape: Shape,
        role: Role,
        rank: Option<u8>,
        tag: Option<String>,
        anchor: Anchor,
    },
    /// Dark-glass 10-degree slanted HUD plate with role-coloured glow border, left accent
    /// bar, optional built-in icon (`crate::icon`), and crisp text (e.g. "12.5人分").
    Plate {
        at: (f32, f32),
        height: f32,
        align: Align,
        role: Role,
        icon: Option<String>,
        text: String,
        anchor: Anchor,
    },
    /// Vertical dark-glass list panel (e.g. reserved items along the left edge of a shop).
    List {
        at: (f32, f32),
        width: f32,
        title: String,
        role: Role,
        items: Vec<ListItem>,
        anchor: Anchor,
    },
    /// Glowing directional tactical arrow with an optional guidance plate (e.g. normal
    /// mission navigation to another area).
    Arrow {
        at: (f32, f32),
        size: f32,
        direction: Direction,
        role: Role,
        label: Option<String>,
        anchor: Anchor,
    },
    /// Dark-glass slanted Tactical HUD scroll-seek panel with glowing double chevron and target
    /// summary indicating off-screen targets above or below a scrollable list.
    Seek {
        at: (f32, f32),
        direction: Direction,
        role: Role,
        rank: Option<u8>,
        label: String,
        detail: Option<String>,
        anchor: Anchor,
    },
    /// Compact dark-glass rarity-tier material stock table anchored at its bottom-left corner
    /// `(left, bottom)` in 1920x1080 reference coordinates (used on 指名手配 and スケジュール
    /// location cards).
    StockTable {
        bottom_left: (f32, f32),
        width: f32,
        role: Role,
        /// Starting rarity-tier index (`0` = 初級..最上級, `1` = 中級..最上級).
        tier_start: usize,
        rows: Vec<StockRow>,
        anchor: Anchor,
    },
    /// Ultra-compact dark-glass multi-column count grid anchored at its bottom-right corner
    /// `(right, bottom)` in 1920x1080 reference coordinates (used on 任務 for T10/T11
    /// equipment blueprint piece counts).
    CountGrid {
        bottom_right: (f32, f32),
        role: Role,
        /// Optional row grouping stride (e.g. `3` for Attack/Defense/Support triplets; `0` = none).
        group_size: usize,
        columns: Vec<CountColumn>,
        anchor: Anchor,
    },
    /// Compact dark-glass student portrait tile grid anchored at its bottom-left corner
    /// `(left, bottom)` in 1920x1080 reference coordinates (used on 任務 for up to 21 reserved
    /// Hard students, matching 一括掃討's 7 pages x 3 stages limit).
    StudentGrid {
        bottom_left: (f32, f32),
        title: String,
        /// Optional right-aligned overflow caption (e.g. `"ほか 3 名"` when > 21 reserved).
        overflow: Option<String>,
        role: Role,
        /// Number of tile columns per row (`1..=7`).
        columns: usize,
        tiles: Vec<StudentTile>,
        anchor: Anchor,
    },
    /// Compact dark-glass badge showing a student's star/unique-weapon badge (`StarBadge`)
    /// beside their held eleph count, centered at `at` and bounded by `max_width` in 1920x1080
    /// reference coordinates (used above student eleph icons on shop screens).
    ElephBadge {
        at: (f32, f32),
        max_width: f32,
        star: StarBadge,
        count: String,
        count_unread: bool,
        done: bool,
        anchor: Anchor,
    },
}

impl Mark {
    /// Creates a `Mark::Frame` anchored to `Anchor::Middle`.
    pub fn frame(area: Area, shape: Shape, role: Role) -> Self {
        Self::Frame {
            area,
            shape,
            role,
            rank: None,
            tag: None,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a ranked `Mark::Frame` (displaying `#rank` at the top-left corner).
    pub fn ranked_frame(area: Area, shape: Shape, role: Role, rank: u8) -> Self {
        Self::Frame {
            area,
            shape,
            role,
            rank: Some(rank),
            tag: None,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a `Mark::Plate` anchored to `Anchor::Middle`.
    pub fn plate(
        at: (f32, f32),
        height: f32,
        align: Align,
        role: Role,
        text: impl Into<String>,
    ) -> Self {
        Self::Plate {
            at,
            height,
            align,
            role,
            icon: None,
            text: text.into(),
            anchor: Anchor::Middle,
        }
    }

    /// Creates a `Mark::Plate` with a built-in icon resolved via `crate::icon`.
    pub fn icon_plate(
        at: (f32, f32),
        height: f32,
        align: Align,
        role: Role,
        icon: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self::Plate {
            at,
            height,
            align,
            role,
            icon: Some(icon.into()),
            text: text.into(),
            anchor: Anchor::Middle,
        }
    }

    /// Creates a vertical `Mark::List` panel anchored to `Anchor::Middle`.
    pub fn list(
        at: (f32, f32),
        width: f32,
        title: impl Into<String>,
        role: Role,
        items: Vec<ListItem>,
    ) -> Self {
        Self::List {
            at,
            width,
            title: title.into(),
            role,
            items,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a directional `Mark::Arrow` anchored to `Anchor::Middle`.
    pub fn arrow(
        at: (f32, f32),
        size: f32,
        direction: Direction,
        role: Role,
        label: Option<String>,
    ) -> Self {
        Self::Arrow {
            at,
            size,
            direction,
            role,
            label,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a vertical scroll-seek `Mark::Seek` panel anchored to `Anchor::Middle`.
    pub fn seek(
        at: (f32, f32),
        direction: Direction,
        role: Role,
        rank: Option<u8>,
        label: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self::Seek {
            at,
            direction,
            role,
            rank,
            label: label.into(),
            detail,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a compact 4-tier (`tier_start = 0`) material `Mark::StockTable` anchored to
    /// `Anchor::Middle`.
    pub fn stock_table(
        bottom_left: (f32, f32),
        width: f32,
        role: Role,
        rows: Vec<StockRow>,
    ) -> Self {
        Self::stock_table_tiers(bottom_left, width, role, 0, rows)
    }

    /// Creates a compact material `Mark::StockTable` starting at rarity tier `tier_start`
    /// (`0` = 初級, `1` = 中級), anchored to `Anchor::Middle`.
    pub fn stock_table_tiers(
        bottom_left: (f32, f32),
        width: f32,
        role: Role,
        tier_start: usize,
        rows: Vec<StockRow>,
    ) -> Self {
        Self::StockTable {
            bottom_left,
            width,
            role,
            tier_start,
            rows,
            anchor: Anchor::Middle,
        }
    }

    /// Creates an ultra-compact bottom-right anchored `Mark::CountGrid` anchored to
    /// `Anchor::Middle`.
    pub fn count_grid(
        bottom_right: (f32, f32),
        role: Role,
        group_size: usize,
        columns: Vec<CountColumn>,
    ) -> Self {
        Self::CountGrid {
            bottom_right,
            role,
            group_size,
            columns,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a compact bottom-left anchored `Mark::StudentGrid` anchored to `Anchor::Middle`.
    pub fn student_grid(
        bottom_left: (f32, f32),
        title: impl Into<String>,
        overflow: Option<String>,
        role: Role,
        columns: usize,
        tiles: Vec<StudentTile>,
    ) -> Self {
        Self::StudentGrid {
            bottom_left,
            title: title.into(),
            overflow,
            role,
            columns,
            tiles,
            anchor: Anchor::Middle,
        }
    }

    /// Creates a compact centered `Mark::ElephBadge` anchored to `Anchor::Middle`.
    pub fn eleph_badge(
        at: (f32, f32),
        max_width: f32,
        star: StarBadge,
        count: impl Into<String>,
        count_unread: bool,
        done: bool,
    ) -> Self {
        Self::ElephBadge {
            at,
            max_width,
            star,
            count: count.into(),
            count_unread,
            done,
            anchor: Anchor::Middle,
        }
    }

    /// Sets the vertical aspect-ratio anchor (`Top`, `Middle`, or `Bottom`) on this mark.
    #[must_use]
    pub fn with_anchor(mut self, target: Anchor) -> Self {
        match &mut self {
            Self::Frame { anchor, .. }
            | Self::Plate { anchor, .. }
            | Self::List { anchor, .. }
            | Self::Arrow { anchor, .. }
            | Self::Seek { anchor, .. }
            | Self::StockTable { anchor, .. }
            | Self::CountGrid { anchor, .. }
            | Self::StudentGrid { anchor, .. }
            | Self::ElephBadge { anchor, .. } => *anchor = target,
        }
        self
    }

    /// Short stable variant name used in diagnostics and MCP metadata.
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Frame { .. } => "frame",
            Self::Plate { .. } => "plate",
            Self::List { .. } => "list",
            Self::Arrow { .. } => "arrow",
            Self::Seek { .. } => "seek",
            Self::StockTable { .. } => "stock_table",
            Self::CountGrid { .. } => "count_grid",
            Self::StudentGrid { .. } => "student_grid",
            Self::ElephBadge { .. } => "eleph_badge",
        }
    }
}

/// Coordinate projection from 1920x1080 reference space onto a target pixel surface.
///
/// Uses `screen::unit` and `screen::Anchor` so 16:9 screens map directly and 4:3 or wider
/// windows anchor top/middle/bottom UI bands accurately without distortion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub unit: f32,
    pub scale: f32,
}

impl Viewport {
    /// Creates a viewport for a surface of `width` by `height` pixels, or `None` when the
    /// window is minimized, portrait, or too small to render legible HUD marks.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width < MIN_WIDTH || height < MIN_HEIGHT || width < height {
            return None;
        }
        let unit = screen::unit(width, height);
        let scale = unit / REF_HEIGHT;
        if scale <= 0.0 || !scale.is_finite() {
            return None;
        }
        Some(Self {
            width,
            height,
            unit,
            scale,
        })
    }

    /// Projects a reference point `(x, y)` in `1920x1080` space onto pixel coordinates.
    #[inline]
    pub fn point(&self, (x, y): (f32, f32), anchor: Anchor) -> (f32, f32) {
        let drawn_w = self.unit * (REF_WIDTH / REF_HEIGHT);
        let origin_x = (self.width as f32 - drawn_w) * 0.5;
        let origin_y = anchor.origin(self.height, self.unit);
        (origin_x + x * self.scale, origin_y + y * self.scale)
    }

    /// Projects a normalized point `(nx, ny)` in `[0.0, 1.0]` onto pixel coordinates.
    #[inline]
    pub fn normalized(&self, (nx, ny): (f32, f32), anchor: Anchor) -> (f32, f32) {
        self.point((nx * REF_WIDTH, ny * REF_HEIGHT), anchor)
    }

    /// Projects a reference rectangle `(left, top, right, bottom)` onto pixel coordinates.
    #[inline]
    pub fn area(&self, (left, top, right, bottom): Area, anchor: Anchor) -> Area {
        let (x0, y0) = self.point((left, top), anchor);
        let (x1, y1) = self.point((right, bottom), anchor);
        (x0, y0, x1, y1)
    }

    /// Inverse of `point`: converts a pixel coordinate back to `1920x1080` reference space.
    #[inline]
    pub fn unproject(&self, (px, py): (f32, f32), anchor: Anchor) -> (f32, f32) {
        let drawn_w = self.unit * (REF_WIDTH / REF_HEIGHT);
        let origin_x = (self.width as f32 - drawn_w) * 0.5;
        let origin_y = anchor.origin(self.height, self.unit);
        ((px - origin_x) / self.scale, (py - origin_y) / self.scale)
    }

    /// Converts a bottom-anchored reference Y coordinate into `Anchor::Top` reference space
    /// (unchanged on 16:9, expanded downward on taller 4:3 surfaces).
    #[inline]
    pub fn bottom_ref_in_top(&self, bottom_ref_y: f32) -> f32 {
        let (_, py) = self.point((0.0, bottom_ref_y), Anchor::Bottom);
        self.unproject((0.0, py), Anchor::Top).1
    }
}

/// Screen name reported by `title::read` / `shop::told` for the normal items shop.
pub const NORMAL_SHOP_SCREEN: &str = shop::NORMAL_SCREEN;

/// Built-in icon name (`crate::icon`) for credits.
pub const CREDIT_ICON: &str = "currency_icon_gold";

/// Built-in icon name (`crate::icon`) for the top-tier enhancement orb (最上級強化珠).
pub const TOP_ORB_ICON: &str = "equipment_icon_exp_3";

/// Built-in icon name (`crate::icon`) for the top-tier activity report (最上級レポート).
pub const TOP_REPORT_ICON: &str = "item_icon_expitem_3";

/// Normal items shop Tactical HUD plate band in 1920x1080 reference coordinates (`Anchor::Top`).
///
/// Measured on `tests/fixtures/titles/shop-normal.png` (2370x1333) and `tests/fixtures/shops/*.png`:
/// - The "フィルター" button starts at `x ≈ 1346`, vertically centered at `y ≈ 130` (matching
///   `shop::COINS_ROW = 0.12 * 1080 = 129.6`).
/// - The shop product grid begins at `x ≈ 936`.
/// - Anchoring the credit plate `Align::Right` at `x = 1118` and the enhancement orb plate
///   `Align::Left` at `x = 1134` guarantees a fixed 16 px visual gap between the two slanted
///   plates for any digit width while keeping both plates cleanly inside `[936, 1340]`.
const NORMAL_PLATE_Y: f32 = 130.0;
const NORMAL_PLATE_HEIGHT: f32 = 46.0;
const NORMAL_CREDIT_RIGHT_X: f32 = 1118.0;
const NORMAL_ORB_LEFT_X: f32 = 1134.0;

/// Month-end shop vertical reservation list placement in 1920x1080 reference coordinates
/// (`Anchor::Top`).
///
/// Measured on `tests/fixtures/shops/*.png`:
/// - Left shop navigation menu ends at `x ≈ 345`.
/// - Shop product grid starts at `x ≈ 936`, `y ≈ 184`.
/// - Placing a 360 px wide panel at `x = 556, y = 184` spans `x = [556, 916]`, sitting 20 px
///   left of the product grid and over 210 px clear of the navigation menu.
const MONTH_END_LIST_AT: (f32, f32) = (556.0, 184.0);
const MONTH_END_LIST_WIDTH: f32 = 360.0;
const MONTH_END_LIST_TITLE: &str = "予約リスト";
/// Maximum visible rows in the month-end reservation list before summarizing overflow so the
/// panel never runs off the bottom edge of a 1080p client area.
const MONTH_END_MAX_ROWS: usize = 22;

/// Live frame layout of the currently open shop screen, updated at 60 fps while scrolling.
#[derive(Debug, Clone, PartialEq)]
pub struct ShopView {
    pub shop: &'static str,
    pub cards: Vec<VisibleCard>,
}

/// Item and equipment list progress Tactical HUD plate placement in 1920x1080 reference
/// coordinates (`Anchor::Bottom`, `Align::Right`), directly above the left detail banner's
/// 「保有数」 box.
///
/// Measured across 16:9 (`2222x1250`), 4:3 (`1744x1308`), and wide (`2222x1154`) fixtures:
/// - **Items (`List::Items`)**: dark-navy detail banner spans `y = 706.8..837.2` with right edge
///   `x = 885.7` (`保有数` box `x = 729.3..863.2, y = 718.8..818.2`). Centering a 44 px plate at
///   `y = 673.0` (`651.0..695.0`) leaves ~12 px above the banner top and aligns its 10-degree
///   right edge flush with the banner right edge above `保有数`.
/// - **Equipment (`List::Equipment`)**: dark-navy detail banner spans `y = 827.7..959.9` with
///   right edge `x = 954.0` (`保有数` box `x = 799.3..933.2, y = 846.7..944.4`, `リスト` panel
///   left edge `x ≈ 999.7`). Centering a 44 px plate at `y = 794.0` (`772.0..816.0`) leaves
///   ~12 px above the banner top and ~46 px clear of the `リスト` panel.
const LIST_PROGRESS_HEIGHT: f32 = 44.0;
const ITEMS_PROGRESS_AT: (f32, f32) = (886.0, 673.0);
const EQUIPMENT_PROGRESS_AT: (f32, f32) = (954.0, 794.0);

/// Live per-screen observations currently active on the game window.
#[derive(Debug, Default, Clone, Copy)]
pub struct ScreenViews<'a> {
    pub list_progress: Option<&'a ListProgress>,
    pub shop: Option<&'a ShopView>,
    pub scrimmage: Option<&'a ScrimmageSeen>,
    pub commission: Option<&'a CommissionSeen>,
    pub mission: Option<&'a MissionSeen>,
    pub bounty: Option<&'a BountySeen>,
    pub schedule: Option<&'a ScheduleSeen>,
    pub schedule_chosen: Option<&'a ScheduleChosenSeen>,
    pub schedule_rooms: Option<&'a ScheduleRoomsSeen>,
}

/// Builds Tactical HUD overlay marks for the currently active game screen.
///
/// Acts as the central screen-guide dispatcher so sibling overlay screens (list progress,
/// scrimmages, bounties, schedules, normal missions, commissions) plug into their own arms
/// without touching other screens.
pub fn for_screen(snapshot: &Snapshot, place: Option<Place>, views: ScreenViews<'_>) -> Vec<Mark> {
    if let Some(progress) = views.list_progress {
        return for_list_progress(progress);
    }
    if let Some(seen) = views.scrimmage {
        return for_scrimmage(seen, &snapshot.work.schools);
    }
    if let Some(seen) = views.commission {
        return for_commission(seen, &snapshot.work.commissions);
    }
    if let Some(seen) = views.mission {
        let equipment_read = snapshot.read_at.equipment.is_some() || !snapshot.equipment.is_empty();
        return for_mission(
            seen,
            snapshot.work.farm.as_ref(),
            &snapshot.work.slots,
            equipment_read,
            &snapshot.hard,
        );
    }
    if let Some(seen) = views.bounty {
        return for_bounty(seen, &snapshot.work.bounties);
    }
    if let Some(seen) = views.schedule {
        return for_schedule(seen, &snapshot.kinds.schools);
    }
    if let Some(seen) = views.schedule_rooms {
        return for_schedule_rooms(seen, &snapshot.kinds.schools, &snapshot.kinds.skill_boxes);
    }
    if let Some(seen) = views.schedule_chosen {
        return for_schedule_chosen(seen, &snapshot.kinds.schools, &snapshot.kinds.skill_boxes);
    }
    let Some(place) = place else {
        return Vec::new();
    };
    match place {
        Place::Screen(NORMAL_SHOP_SCREEN | shop::ARENA_SCREEN) | Place::Shop(_) => {
            for_shop(snapshot, place, views.shop)
        }
        Place::Screen(_) | Place::Schedule(_) => Vec::new(),
    }
}

/// Builds the live reading/update progress Tactical HUD plate shown directly above 「保有数」
/// while on the アイテム (`List::Items`) or 装備 (`List::Equipment`) screen.
pub fn for_list_progress(progress: &ListProgress) -> Vec<Mark> {
    let at = match progress.list {
        List::Items => ITEMS_PROGRESS_AT,
        List::Equipment => EQUIPMENT_PROGRESS_AT,
    };
    let role = if progress.updated > 0 {
        Role::Good
    } else if progress.read > 0 {
        Role::Recommend
    } else {
        Role::Neutral
    };
    let text = format!(
        "読取 {} / 更新 {}",
        view::format_count(crate::quantity::Count::Exact(progress.read)),
        view::format_count(crate::quantity::Count::Exact(progress.updated)),
    );
    vec![
        Mark::plate(at, LIST_PROGRESS_HEIGHT, Align::Right, role, text).with_anchor(Anchor::Bottom),
    ]
}

/// Builds Tactical HUD overlay marks for shop screens:
/// - `Place::Screen("ショップ: 通常アイテム")`: side-by-side credit and enhancement orb plates.
/// - `Place::Screen("ショップ: 戦術対抗戦")`: compact star/unique-weapon + held eleph count badge
///   above each visible student eleph icon (overlay-only; non-eleph items receive no badge).
/// - `Place::Shop("カケラ(文字)")`: compact star/unique-weapon + held eleph count badge above
///   each currently visible student eleph icon.
/// - `Place::Shop(name)` for month-end shops (`strategy::SHOPS`): left reservation list and
///   purchase button highlight frames for currently visible purchasable reserved cards, plus
///   compact star/unique-weapon + held eleph count badges above visible student eleph icons.
pub fn for_shop(snapshot: &Snapshot, place: Place, shop_view: Option<&ShopView>) -> Vec<Mark> {
    match place {
        Place::Screen(NORMAL_SHOP_SCREEN) => {
            let orbs = snapshot
                .kinds
                .enhancements
                .iter()
                .find(|row| row.category == "Exp");
            for_normal_shop(&snapshot.work.commissions, orbs)
        }
        Place::Screen(shop::ARENA_SCREEN) => {
            let visible = shop_view
                .filter(|view| view.shop == shop::ARENA_SCREEN)
                .map_or(&[][..], |view| view.cards.as_slice());
            eleph_badges_for_cards(&snapshot.students, &snapshot.items, visible)
        }
        Place::Shop(shop) => {
            let visible = shop_view
                .filter(|view| view.shop == shop)
                .map_or(&[][..], |view| view.cards.as_slice());
            if shop == shop::LASTING {
                eleph_badges_for_cards(&snapshot.students, &snapshot.items, visible)
            } else {
                let mut marks = for_month_end_shop(
                    shop,
                    &snapshot.month_end,
                    &snapshot.shops,
                    &snapshot.reserved,
                    visible,
                );
                marks.extend(eleph_badges_for_cards(
                    &snapshot.students,
                    &snapshot.items,
                    visible,
                ));
                marks
            }
        }
        Place::Screen(_) | Place::Schedule(_) => Vec::new(),
    }
}

/// Builds one compact `Mark::ElephBadge` above each visible student eleph icon (`card.eleph`),
/// skipping non-eleph items (BDs, tech notes, ooparts, reports, credits, choice boxes, etc.),
/// reusing `StarBadge::from_star` (yellow 1..4 / cyan 1..4 / grey `?`) and the held eleph count
/// (`"0"` when confirmed empty, `"?"` when unread, green at 固有4).
pub fn eleph_badges_for_cards(
    students: &[StudentRow],
    items: &[Row],
    visible_cards: &[VisibleCard],
) -> Vec<Mark> {
    visible_cards
        .iter()
        .filter(|card| card.eleph)
        .map(|card| {
            let star = students
                .iter()
                .find(|s| s.id == card.id)
                .and_then(|s| plan::star_of(&s.training));
            let badge = StarBadge::from_star(star);
            let done = star == Some(plan::TOP_STAR);
            let (count, count_unread) = match items.iter().find(|r| r.id == card.id) {
                Some(row) => (view::format_count(row.count), false),
                None => ("?".to_owned(), true),
            };
            let cx = f32::midpoint(card.icon_area.0, card.icon_area.2);
            let cy = card.icon_area.1 + ELEPH_BADGE_CENTER_Y_OFFSET;
            let max_width = (card.icon_area.2 - card.icon_area.0 - ELEPH_BADGE_MARGIN_X).max(48.0);
            Mark::eleph_badge((cx, cy), max_width, badge, count, count_unread, done)
                .with_anchor(Anchor::Top)
        })
        .collect()
}

/// Builds `Mark::ElephBadge` marks for visible student eleph cards on `カケラ(文字)`.
pub fn for_kakera_shop(
    students: &[StudentRow],
    items: &[Row],
    visible_cards: &[VisibleCard],
) -> Vec<Mark> {
    eleph_badges_for_cards(students, items, visible_cards)
}

/// Maps `view::normal_item_rows` tone (`fewer_red = true` on the Work tab) to overlay `Role`:
/// higher stock is green (`Role::Good`), lower stock is red (`Role::Urgent`), tie or unknown is
/// neutral (`Role::Neutral`).
const fn normal_shop_role(tone: Option<Tone>) -> Role {
    match tone {
        Some(Tone::More) => Role::Good,
        Some(Tone::Fewer) => Role::Urgent,
        _ => Role::Neutral,
    }
}

/// Builds the two side-by-side Tactical HUD plates for the normal items shop ("通常アイテム"):
/// credit person-equivalents on the left and top-tier enhancement orb person-equivalents on the
/// right, sitting to the left of the "フィルター" button.
pub fn for_normal_shop(commissions: &CommissionRow, orbs: Option<&Enhancement>) -> Vec<Mark> {
    let rows = view::normal_item_rows(commissions, orbs);
    let credit_row = rows.first();
    let orb_row = rows.get(1);

    let credit_text = credit_row.map_or_else(|| "?".to_owned(), |r| r.students.clone());
    let credit_role = normal_shop_role(credit_row.and_then(|r| r.tone));

    let orb_text = orb_row.map_or_else(|| "?".to_owned(), |r| r.students.clone());
    let orb_role = normal_shop_role(orb_row.and_then(|r| r.tone));
    let orb_icon = orbs
        .and_then(|e| e.tiers.last().and_then(|cell| cell.as_ref()))
        .map_or(TOP_ORB_ICON, |cell| cell.icon.as_str());

    vec![
        Mark::icon_plate(
            (NORMAL_CREDIT_RIGHT_X, NORMAL_PLATE_Y),
            NORMAL_PLATE_HEIGHT,
            Align::Right,
            credit_role,
            CREDIT_ICON,
            credit_text,
        )
        .with_anchor(Anchor::Top),
        Mark::icon_plate(
            (NORMAL_ORB_LEFT_X, NORMAL_PLATE_Y),
            NORMAL_PLATE_HEIGHT,
            Align::Left,
            orb_role,
            orb_icon,
            orb_text,
        )
        .with_anchor(Anchor::Top),
    ]
}

/// Resolves the built-in coin icon name (`crate::icon`) for a reservation row on a multi-coin
/// month-end shop from `PlanShop::coins` or `ShopRow::coins`.
fn resolve_coin_icon(
    coin_name: &str,
    plan_coin: Option<&strategy::PlanCoin>,
    plan_shop: Option<&PlanShop>,
    raw_shop: Option<&ShopRow>,
) -> Option<String> {
    plan_coin
        .map(|c| c.icon.as_str())
        .filter(|icon| !icon.is_empty())
        .or_else(|| {
            plan_shop
                .and_then(|s| s.coins.iter().find(|c| c.name == coin_name))
                .map(|c| c.icon.as_str())
                .filter(|icon| !icon.is_empty())
        })
        .or_else(|| {
            raw_shop
                .and_then(|s| s.coins.iter().find(|c| c.name == coin_name))
                .map(|c| c.icon.as_str())
                .filter(|icon| !icon.is_empty())
        })
        .map(str::to_owned)
}

/// Builds a reservation list row for an entry stored in `reserved` that was not present in
/// `plan_shop.cards`, resolving item name, stock, item icon, and coin icon from `shop_rows`.
fn month_end_fallback_item(
    entry: &Reserve,
    plan_shop: Option<&PlanShop>,
    raw_shop: Option<&ShopRow>,
    visible_cards: &[VisibleCard],
    multi_coin: bool,
) -> ListItem {
    let visible = visible_cards
        .iter()
        .find(|v| v.id == entry.id && v.coin == entry.coin);
    let good = raw_shop.and_then(|s| s.goods.iter().find(|g| g.id == entry.id));
    let label = good.map_or_else(|| entry.coin.clone(), |g| g.name.clone());
    let raw_left = raw_shop.and_then(|s| {
        let coin_idx = s.coins.iter().position(|c| c.name == entry.coin)?;
        good?.offers.get(coin_idx)?.as_ref().map(|o| o.left)
    });
    let left = visible.map(|v| v.left).or(raw_left);
    let done = left == Some(0);
    let (role, detail) = match (visible.is_some(), left) {
        (_, Some(0)) => (Role::Good, Some("済".to_owned())),
        (true, Some(n)) => (Role::Urgent, Some(format!("あと{n}回"))),
        (false, Some(n)) => (Role::Recommend, Some(format!("あと{n}回"))),
        (_, None) => (Role::Recommend, None),
    };
    let mut item = ListItem::new(label, role).with_done(done);
    if let Some(g) = good
        && !g.icon.is_empty()
    {
        item = item.with_icon(g.icon.clone());
    }
    if multi_coin && let Some(coin_icon) = resolve_coin_icon(&entry.coin, None, plan_shop, raw_shop)
    {
        item = item.with_coin_icon(coin_icon);
    }
    if let Some(detail) = detail {
        item = item.with_detail(detail);
    }
    item
}

/// Builds Tactical HUD marks for a month-end shop (`strategy::SHOPS`):
/// - A vertical `Mark::List` to the left of the product grid listing the shop's reserved items
///   (no list indices or off-screen scroll arrows), with purchased ("済") rows moved to the tail
///   and multi-coin shops (`総力戦`, `大決戦`) distinguished via built-in coin icons.
/// - A prominent `Mark::Frame` (`Role::Urgent`, `Shape::Rounded`) around the clickable purchase
///   button of every reserved item currently visible on screen with remaining stock (`left > 0`).
///
/// Returns an empty vector for unsupported shops (such as `カケラ(文字)`) or when the shop has
/// no reserved items.
pub fn for_month_end_shop(
    shop: &str,
    plan_shops: &[PlanShop],
    shop_rows: &[ShopRow],
    reserved: &BTreeSet<Reserve>,
    visible_cards: &[VisibleCard],
) -> Vec<Mark> {
    if !strategy::SHOPS.contains(&shop) {
        return Vec::new();
    }
    let plan_shop = plan_shops.iter().find(|s| s.name == shop);
    let raw_shop = shop_rows.iter().find(|s| s.name == shop);
    let multi_coin =
        plan_shop.is_some_and(|s| s.coins.len() > 1) || raw_shop.is_some_and(|s| s.coins.len() > 1);

    let mut list_items = Vec::new();
    let mut listed_keys: BTreeSet<(i64, String)> = BTreeSet::new();

    if let Some(plan) = plan_shop {
        for card in plan.cards.iter().filter(|c| c.reserved) {
            let plan_coin = plan.coins.get(card.coin);
            let coin_name = plan_coin.map_or("", |coin| coin.name.as_str());
            listed_keys.insert((card.id, coin_name.to_owned()));

            let visible = visible_cards
                .iter()
                .find(|v| v.id == card.id && v.coin == coin_name);
            let left = visible.map_or(card.left, |v| v.left);
            let done = left == 0;
            let (role, detail) = if done {
                (Role::Good, "済".to_owned())
            } else if visible.is_some() {
                (Role::Urgent, format!("あと{left}回"))
            } else {
                (Role::Recommend, format!("あと{left}回"))
            };

            let mut item = ListItem::new(card.name.clone(), role)
                .with_detail(detail)
                .with_done(done);
            if !card.icon.is_empty() {
                item = item.with_icon(card.icon.clone());
            }
            if multi_coin
                && let Some(coin_icon) =
                    resolve_coin_icon(coin_name, plan_coin, plan_shop, raw_shop)
            {
                item = item.with_coin_icon(coin_icon);
            }
            list_items.push(item);
        }
    }

    for entry in reserved.iter().filter(|r| r.shop == shop) {
        if listed_keys.insert((entry.id, entry.coin.clone())) {
            list_items.push(month_end_fallback_item(
                entry,
                plan_shop,
                raw_shop,
                visible_cards,
                multi_coin,
            ));
        }
    }

    if list_items.is_empty() {
        return Vec::new();
    }

    // Move purchased ("済") rows to the tail while keeping relative order within unpurchased and
    // within purchased rows. Sorting before truncation keeps unpurchased rows first on overflow.
    list_items.sort_by_key(|item| item.done);

    if list_items.len() > MONTH_END_MAX_ROWS {
        let omitted = list_items.len() - (MONTH_END_MAX_ROWS - 1);
        list_items.truncate(MONTH_END_MAX_ROWS - 1);
        list_items.push(ListItem::new(format!("ほか {omitted} 件"), Role::Neutral));
    }

    let mut marks = Vec::with_capacity(1 + visible_cards.len());
    marks.push(
        Mark::list(
            MONTH_END_LIST_AT,
            MONTH_END_LIST_WIDTH,
            MONTH_END_LIST_TITLE,
            Role::Recommend,
            list_items,
        )
        .with_anchor(Anchor::Top),
    );

    for card in visible_cards {
        if card.left > 0 && listed_keys.contains(&(card.id, card.coin.clone())) {
            marks.push(
                Mark::frame(card.buy_area, Shape::Rounded, Role::Urgent).with_anchor(Anchor::Top),
            );
        }
    }

    marks
}

/// Reference height of the bottom-left `n人分` plate placed on select-screen cards
/// (Scrimmage Academy Select and Special Commission Request Select).
const CARD_PLATE_HEIGHT: f32 = 44.0;
/// Horizontal inset from a select-screen card's left edge to the plate's left edge.
const CARD_PLATE_INSET_X: f32 = 12.0;
/// Vertical inset from a select-screen card's bottom edge to the plate's bottom edge.
const CARD_PLATE_INSET_Y: f32 = 10.0;

/// Computes the `(x, y)` anchor for an `Align::Left` bottom-left plate inside `area`.
const fn card_bottom_left_plate_at(area: Area) -> (f32, f32) {
    (
        area.0 + CARD_PLATE_INSET_X,
        area.3 - CARD_PLATE_INSET_Y - CARD_PLATE_HEIGHT * 0.5,
    )
}

/// Generates Tactical HUD overlay marks for a 学園交流会 (Scrimmage) screen.
///
/// - On Academy Select, places one `n人分` plate (`Mark::Plate`, `Align::Left`) at the
///   bottom-left of each of the 3 school cards (トリニティ, ゲヘナ, ミレニアム) using the
///   same inset and height convention as Special Commission Request Select, matching the Work
///   tab's number formatting (`view::school_cells`) and priority colour coding (`Role::Urgent`
///   for `SchoolRow::first`, `Role::Neutral` for the others). When remaining tickets are
///   confirmed greater than 0, also surrounds the top recommended school card
///   (`SchoolRow::first`) with an urgent red `Mark::Frame`.
/// - On Stage List, surrounds the highest-difficulty stage (Stage D)'s `入場` button with an
///   urgent red slanted `Mark::Frame` only when remaining tickets are confirmed greater than 0.
pub fn for_scrimmage(seen: &ScrimmageSeen, schools: &[SchoolRow]) -> Vec<Mark> {
    let has_tickets = seen.tickets.is_some_and(|n| n > 0);
    match &seen.screen {
        ScrimmageScreen::AcademySelect { cards } => {
            let mut marks = Vec::with_capacity(4);
            for (card, school) in cards.iter().zip(schools.iter()) {
                let cells = view::school_cells(school);
                let role = if school.first {
                    Role::Urgent
                } else {
                    Role::Neutral
                };
                if school.first && has_tickets {
                    marks.push(
                        Mark::frame(*card, Shape::Rounded, Role::Urgent).with_anchor(Anchor::Top),
                    );
                }
                marks.push(
                    Mark::plate(
                        card_bottom_left_plate_at(*card),
                        CARD_PLATE_HEIGHT,
                        Align::Left,
                        role,
                        cells.students,
                    )
                    .with_anchor(Anchor::Top),
                );
            }
            marks
        }
        ScrimmageScreen::StageList { enter_button } => {
            if has_tickets {
                vec![
                    Mark::frame(*enter_button, Shape::Slanted, Role::Urgent)
                        .with_anchor(Anchor::Top),
                ]
            } else {
                Vec::new()
            }
        }
    }
}

/// Maps `view::commission_rows` tone (`fewer_red = false` on the Work tab) to overlay `Role`:
/// higher stock is green (`Role::Good`), lower stock is gold (`Role::Warn`), tie or unknown is
/// neutral (`Role::Neutral`).
const fn commission_role(tone: Option<Tone>) -> Role {
    match tone {
        Some(Tone::More) => Role::Good,
        Some(Tone::Fewer) => Role::Warn,
        _ => Role::Neutral,
    }
}

/// Generates Tactical HUD overlay marks for a 特別依頼 (Special Commission) screen.
///
/// - On Request Select (`依頼選択`), places one icon + `n人分` plate (`Mark::Plate`) at the
///   bottom-left of each card's left illustration:
///   - 拠点防衛 (index 0): top-tier report icon + report `n人分`
///   - クレジット回収 (index 1): credit icon + credit `n人分`
///
///   Calculation and colour roles match `view::commission_rows` on the Work tab.
/// - On Stage Select (`ステージ選択`), surrounds Stage 14 (`N`)'s slanted `入場` button with
///   an urgent red slanted `Mark::Frame`; emits nothing when Stage 14 is scrolled out of view.
pub fn for_commission(seen: &CommissionSeen, commissions: &CommissionRow) -> Vec<Mark> {
    match &seen.screen {
        CommissionScreen::RequestSelect { illustrations, .. } => {
            let [reports, credits] = view::commission_rows(commissions);
            let report_icon = commissions
                .report_tiers
                .iter()
                .rev()
                .flatten()
                .find(|cell| !cell.icon.is_empty())
                .map_or(TOP_REPORT_ICON, |cell| cell.icon.as_str());

            let entries = [
                (illustrations[0], &reports, report_icon),
                (illustrations[1], &credits, CREDIT_ICON),
            ];
            entries
                .into_iter()
                .map(|(illust, row, icon)| {
                    Mark::icon_plate(
                        card_bottom_left_plate_at(illust),
                        CARD_PLATE_HEIGHT,
                        Align::Left,
                        commission_role(row.tone),
                        icon,
                        row.students.clone(),
                    )
                    .with_anchor(Anchor::Top)
                })
                .collect()
        }
        CommissionScreen::StageSelect { stage_14_enter } => match stage_14_enter {
            Some(enter_button) => vec![
                Mark::frame(*enter_button, Shape::Slanted, Role::Urgent).with_anchor(Anchor::Top),
            ],
            None => Vec::new(),
        },
    }
}

/// Reference size of the `<` and `>` tactical navigation chevrons on the 任務 Normal screen.
const MISSION_ARROW_SIZE: f32 = 64.0;

/// Extracts `(area, stage)` from a stage name such as `"28-1"` -> `Some((28, 1))`.
fn parse_stage_id(name: &str) -> Option<(u32, u32)> {
    let (area, stage) = name.split_once('-')?;
    Some((area.parse().ok()?, stage.parse().ok()?))
}

/// Returns `(min_stage, max_stage)` among currently visible stage rows belonging to `seen.area`,
/// or `None` when no rows are visible.
fn visible_stage_range(seen: &MissionSeen) -> Option<(u32, u32)> {
    let mut stages = seen
        .stages
        .iter()
        .filter(|s| s.area == seen.area)
        .map(|s| s.stage);
    let first = stages.next()?;
    Some(stages.fold((first, first), |(lo, hi), s| (lo.min(s), hi.max(s))))
}

/// Semantic accent role for Top 3 Normal mission recommendations after the golden ratio is
/// reached (chosen for crisp visual contrast against the sky-cyan `入場` button).
const fn mission_rank_role(rank: u8) -> Role {
    match rank {
        1 => Role::Pick,
        2 => Role::Warn,
        _ => Role::Good,
    }
}

/// Formats a concise Japanese navigation label for off-area mission targets so it fits
/// cleanly beneath the `<` / `>` arrows without encroaching on stage `入場` buttons.
fn mission_arrow_label(rank: Option<u8>, area: u32, stage: &str, count: usize) -> String {
    let suffix = if count > 1 { " など" } else { "" };
    match rank {
        Some(r) => format!("#{r} {stage}{suffix}"),
        None => format!("Area {area} ({stage}{suffix})"),
    }
}

/// Formats the optional secondary pill text for a vertical scroll-seek panel when multiple
/// same-area targets are clipped in the same direction.
fn mission_seek_detail(count: usize) -> Option<String> {
    (count > 1).then(|| format!("他{}件", count - 1))
}

/// Bottom-right anchor of the ultra-compact equipment stock `Mark::CountGrid` on 任務 in
/// 1920x1080 reference coordinates (`Anchor::Middle`).
///
/// Measured on live `2354x1324` 任務 captures:
/// - Stage list panel begins at `x ≈ 1001.6` (`992.0` leaves ~10 px clearance to its left).
/// - Left card's bottom white bar (`スター獲得状況` / `獲得済み` / `一括掃討`) begins at
///   `y ≈ 826.3`, with `一括掃討` at `y ≈ 845..922` (`818.0` stays strictly above the bar).
/// - Campaign banner ends at `y ≈ 496.0`; 9 grouped rows with a 20 px header measure 309 px
///   tall (`y = 509..818`), leaving 13 px clear below the campaign banner even when 2 columns
///   (T10 + Area 31's 6 T11 equipments) are shown side-by-side (`x = 806..992`).
const MISSION_EQUIP_BOTTOM_RIGHT: (f32, f32) = (992.0, 818.0);
/// Maximum equipment rows per column (3 attack + 3 defense + 3 support) before wrapping into
/// an adjacent narrow column (e.g. T11 beside T10).
const MISSION_EQUIP_ROWS_PER_COL: usize = 9;
/// Row grouping stride matching Blue Archive's Attack / Defense / Support equipment triplets.
const MISSION_EQUIP_GROUP_SIZE: usize = 3;

/// Bottom-left placement of the reserved Hard students `Mark::StudentGrid` above
/// `☆ スター獲得状況` on 任務 in 1920x1080 reference coordinates (`Anchor::Middle`).
///
/// Measured on live `2354x1324` 任務 captures:
/// - `☆ スター獲得状況` + gold progress bar spans `x ≈ 162..492`, `y ≈ 845..920`; the bottom
///   white bar starts at `y ≈ 826.3`, so `bottom = 818.0` stays strictly above the bar.
/// - The campaign banner ends at `y ≈ 496.0`; 3 rows of 86 px tiles plus a 20 px header measure
///   299 px tall (`y = 519..818`), leaving 23 px clear below the campaign banner.
/// - A full 7-column grid (21 students = 一括掃討's 7 pages x 3 stages cap) measures 590 px wide:
///   at `x = 148..738` it stays 68 px clear of Area 31's 2-column equipment grid (`x = 806..992`),
///   and even when shifted to `x = 204..794` to clear a wide unmet `<` arrow plate (`x ≈ 24..198`,
///   `y ≈ 573..605`), it still leaves a 12 px gap before `x = 806`.
const MISSION_HARD_GRID_LEFT: f32 = 148.0;
const MISSION_HARD_GRID_LEFT_CLEAR_ARROW: f32 = 204.0;
const MISSION_HARD_GRID_BOTTOM: f32 = 818.0;
const MISSION_HARD_GRID_TITLE: &str = "任務 Hard 予約";
/// Maximum reserved Hard students displayed in full (7 sweep preset pages x 3 stages = 21).
pub const MISSION_HARD_MAX_VISIBLE: usize = 21;
/// Maximum tile columns per row (7 columns x 3 rows = 21 students).
const MISSION_HARD_MAX_COLS: usize = 7;

/// Extracts the numeric equipment tier from an icon identifier such as
/// `"equipment_icon_hat_tier10"` (`Some(10)`) or `"equipment_icon_hat_tier11"` (`Some(11)`).
fn slot_tier_from_icon(icon: &str) -> Option<u32> {
    let rest = icon.rsplit_once("_tier")?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Derives a column header caption from a chunk of equipment slots (e.g. `"T10 個分"` or
/// `"T11 個分"` when all icon tiers in the chunk agree, or `"個分"` if mixed/unknown).
fn mission_equipment_column_header(chunk: &[SlotRow], col_idx: usize) -> String {
    let mut tiers = chunk.iter().filter_map(|s| slot_tier_from_icon(&s.icon));
    if let Some(first) = tiers.next() {
        if tiers.all(|t| t == first) {
            return format!("T{first} 個分");
        }
        return "個分".to_owned();
    }
    format!("T{} 個分", 10 + col_idx)
}

/// Formats one equipment slot's top-tier blueprint stock into a `CountEntry` matching the Work
/// tab's `view::stock_cells` thresholds (`< 1.0` urgent red, `< golden` warn gold, `>= golden`
/// sufficient green), or muted `"—"` when equipment has not been read yet.
fn mission_equipment_entry(slot: &SlotRow, equipment_read: bool) -> CountEntry {
    let icon = (!slot.icon.is_empty()).then(|| slot.icon.clone());
    if !equipment_read {
        return CountEntry {
            icon,
            value: StockValue {
                text: "—".to_owned(),
                role: Role::Neutral,
                unread: true,
            },
        };
    }
    let cells = view::stock_cells(&slot.top, slot.golden.students);
    let role = match cells.tone {
        Some(Tone::Short) => Role::Urgent,
        Some(Tone::Low) => Role::Warn,
        _ => Role::Good,
    };
    CountEntry {
        icon,
        value: StockValue {
            text: cells
                .pieces
                .strip_suffix("個分")
                .unwrap_or(&cells.pieces)
                .to_owned(),
            role,
            unread: false,
        },
    }
}

/// Builds the ultra-compact multi-column equipment stock `Mark::CountGrid` placed above
/// `一括掃討` and immediately left of the stage list.
///
/// Today's 9 T10 slots render as a single 98 px-wide column (`x = 894..992`, `y = 509..818`).
/// When higher-tier equipment (e.g. Area 31's 6 T11 slots) expands `slots` past 9 items, the
/// grid wraps into adjacent 78 px columns growing leftward away from the stage list while
/// keeping height fixed at 309 px.
pub fn mission_equipment_grid(slots: &[SlotRow], equipment_read: bool) -> Option<Mark> {
    if slots.is_empty() {
        return None;
    }
    let columns: Vec<CountColumn> = slots
        .chunks(MISSION_EQUIP_ROWS_PER_COL)
        .enumerate()
        .map(|(col_idx, chunk)| CountColumn {
            header: Some(mission_equipment_column_header(chunk, col_idx)),
            entries: chunk
                .iter()
                .map(|slot| Some(mission_equipment_entry(slot, equipment_read)))
                .collect(),
        })
        .collect();
    Some(
        Mark::count_grid(
            MISSION_EQUIP_BOTTOM_RIGHT,
            Role::Recommend,
            MISSION_EQUIP_GROUP_SIZE,
            columns,
        )
        .with_anchor(Anchor::Middle),
    )
}

/// Builds the compact reserved 任務 Hard student portrait grid positioned above
/// `☆ スター獲得状況`, showing each reserved student's face icon (`card.icon`), a 5-pointed star
/// containing their star / unique weapon tier digit, and their held eleph count.
///
/// Always displays up to `MISSION_HARD_MAX_VISIBLE` (21 = 7 sweep preset pages x 3 stages)
/// students in balanced rows (up to 7 columns x 3 rows) without dropping any; when more than 21
/// are reserved, keeps all 21 tiles visible and shows `"ほか N 名"` in the header. Returns `None`
/// when no Hard students are reserved.
pub fn mission_hard_grid(hard: &[HardCard], clear_left_arrow_plate: bool) -> Option<Mark> {
    let reserved: Vec<&HardCard> = hard.iter().filter(|card| card.reserved).collect();
    if reserved.is_empty() {
        return None;
    }

    let overflow = (reserved.len() > MISSION_HARD_MAX_VISIBLE)
        .then(|| format!("ほか {} 名", reserved.len() - MISSION_HARD_MAX_VISIBLE));
    let tiles: Vec<StudentTile> = reserved
        .into_iter()
        .take(MISSION_HARD_MAX_VISIBLE)
        .map(|card| {
            let (count, count_unread) = match card.held {
                Some(n) => (view::format_count(n), false),
                None => ("?".to_owned(), true),
            };
            let fallback_label = card
                .name
                .strip_suffix("の神名文字")
                .unwrap_or(&card.name)
                .to_owned();
            StudentTile {
                icon: (!card.icon.is_empty()).then(|| card.icon.clone()),
                fallback_label,
                star: StarBadge::from_star(card.star),
                count,
                count_unread,
                done: card.done,
            }
        })
        .collect();

    let rows = tiles.len().div_ceil(MISSION_HARD_MAX_COLS);
    let columns = tiles.len().div_ceil(rows);
    let left = if clear_left_arrow_plate && rows >= 2 {
        MISSION_HARD_GRID_LEFT_CLEAR_ARROW
    } else {
        MISSION_HARD_GRID_LEFT
    };
    Some(
        Mark::student_grid(
            (left, MISSION_HARD_GRID_BOTTOM),
            MISSION_HARD_GRID_TITLE,
            overflow,
            Role::Recommend,
            columns,
            tiles,
        )
        .with_anchor(Anchor::Middle),
    )
}

/// Generates Tactical HUD overlay marks for a 任務 (Mission) screen.
///
/// - **Normal stage guidance** (`MissionTab::Normal` with a `work::Farm` plan):
///   - **Golden ratio unmet** (`farm.stages` non-empty): highlights the `入場` button of every
///     needed stage currently visible in the displayed area with an urgent slanted `Mark::Frame`.
///   - **Golden ratio reached** (`farm.stages` empty): highlights the `入場` button of any
///     currently visible Top 3 stage (`farm.next[..3]`) with a ranked slanted frame (`#1..#3`).
///   - **Same-area vertical scroll guidance**: when target/recommended stages in `seen.area` fall
///     above (`< min_visible`) and/or below (`> max_visible`) the visible stage range, emits
///     upward and/or downward `Mark::Seek` panels above/below the stage list.
///   - **Other-area guidance**: when target/recommended stages exist in earlier areas
///     (`< seen.area`) and/or later areas (`> seen.area`), emits a glowing `<` and/or `>`
///     `Mark::Arrow` with concise area/mission guidance.
/// - **Equipment blueprint stock (`Mark::CountGrid`)**: on both Normal and Hard tabs, places an
///   ultra-compact icon + piece-count grid above `一括掃討` and immediately left of the stage
///   list whenever `slots` is non-empty.
/// - **Reserved Hard students (`Mark::StudentGrid`)**: on both Normal and Hard tabs, places a
///   compact portrait tile grid above `☆ スター獲得状況` showing up to 21 reserved students
///   (face icon, star + digit badge, and held eleph count) whenever at least one Hard student is
///   reserved.
pub fn for_mission(
    seen: &MissionSeen,
    farm: Option<&Farm>,
    slots: &[SlotRow],
    equipment_read: bool,
    hard: &[HardCard],
) -> Vec<Mark> {
    let mut marks = if seen.tab == MissionTab::Normal
        && let Some(farm) = farm
    {
        if farm.stages.is_empty() {
            for_mission_reached(seen, farm)
        } else {
            for_mission_unmet(seen, farm)
        }
    } else {
        Vec::new()
    };

    // Short reached-ratio labels like `"#2 28-3"` (CJK-weighted width <= 9) stay completely left
    // of the left card (x < 140), while multi-target labels with full-width `"など"` (e.g.
    // `"#2 28-3 など"`, width 12) and unmet labels (`"Area 24 (24-1 など)"`, width 19) extend past
    // x = 148 in the y = 573..605 band.
    let clear_left_arrow_plate = marks.iter().any(|m| {
        matches!(
            m,
            Mark::Arrow {
                direction: Direction::Left,
                label: Some(text),
                ..
            } if text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<usize>() > 9
        )
    });
    if let Some(grid) = mission_equipment_grid(slots, equipment_read) {
        marks.push(grid);
    }
    if let Some(hard_grid) = mission_hard_grid(hard, clear_left_arrow_plate) {
        marks.push(hard_grid);
    }
    marks
}

/// Overlay marks while the golden ratio is unmet: highlight all visible needed stages, guide
/// vertical scroll for same-area off-screen targets, and point `<` / `>` arrows toward needed
/// stages in earlier/later areas.
fn for_mission_unmet(seen: &MissionSeen, farm: &Farm) -> Vec<Mark> {
    let mut marks = Vec::new();
    for stage in &seen.stages {
        if farm.stages.iter().any(|s| s.name == stage.name) {
            marks.push(
                Mark::frame(stage.enter_button, Shape::Slanted, Role::Urgent)
                    .with_anchor(Anchor::Middle),
            );
        }
    }
    if let Some(seek) = mission_unmet_seek(seen, farm, Direction::Up) {
        marks.push(seek);
    }
    if let Some(seek) = mission_unmet_seek(seen, farm, Direction::Down) {
        marks.push(seek);
    }
    if let Some(arrow) = mission_unmet_arrow(seen.area, farm, Direction::Left) {
        marks.push(arrow);
    }
    if let Some(arrow) = mission_unmet_arrow(seen.area, farm, Direction::Right) {
        marks.push(arrow);
    }
    marks
}

fn mission_unmet_seek(seen: &MissionSeen, farm: &Farm, direction: Direction) -> Option<Mark> {
    let (min_vis, max_vis) = visible_stage_range(seen)?;
    let mut matching: Vec<(u32, &str)> = farm
        .stages
        .iter()
        .filter_map(|s| {
            let (area, stage) = parse_stage_id(&s.name)?;
            if area != seen.area {
                return None;
            }
            let in_dir = match direction {
                Direction::Up => stage < min_vis,
                Direction::Down => stage > max_vis,
                _ => false,
            };
            in_dir.then_some((stage, s.name.as_str()))
        })
        .collect();
    matching.sort_by_key(|&(stage, _)| stage);
    matching.dedup_by_key(|entry| entry.0);
    let &(_, featured) = match direction {
        Direction::Up => matching.last()?,
        Direction::Down => matching.first()?,
        _ => return None,
    };
    let at = if direction == Direction::Up {
        mission::UP_SEEK_AT
    } else {
        mission::DOWN_SEEK_AT
    };
    Some(
        Mark::seek(
            at,
            direction,
            Role::Urgent,
            None,
            featured,
            mission_seek_detail(matching.len()),
        )
        .with_anchor(Anchor::Middle),
    )
}

fn mission_unmet_arrow(current_area: u32, farm: &Farm, direction: Direction) -> Option<Mark> {
    let matching: Vec<(u32, &str)> = farm
        .stages
        .iter()
        .filter_map(|s| {
            let (area, _) = parse_stage_id(&s.name)?;
            let in_dir = match direction {
                Direction::Left => area < current_area,
                Direction::Right => area > current_area,
                _ => false,
            };
            in_dir.then_some((area, s.name.as_str()))
        })
        .collect();
    let nearest_area = match direction {
        Direction::Left => matching.iter().map(|&(a, _)| a).max()?,
        Direction::Right => matching.iter().map(|&(a, _)| a).min()?,
        _ => return None,
    };
    let &(_, first_stage) = matching.iter().find(|&&(a, _)| a == nearest_area)?;
    let at = if direction == Direction::Left {
        mission::LEFT_ARROW_AT
    } else {
        mission::RIGHT_ARROW_AT
    };
    let label = mission_arrow_label(None, nearest_area, first_stage, matching.len());
    Some(
        Mark::arrow(at, MISSION_ARROW_SIZE, direction, Role::Urgent, Some(label))
            .with_anchor(Anchor::Middle),
    )
}

/// Overlay marks once the golden ratio is reached: highlight visible Top 3 stages with rank
/// badges `#1..#3`, guide vertical scroll for same-area off-screen Top 3 stages, and point
/// `<` / `>` arrows toward Top 3 stages in earlier/later areas.
fn for_mission_reached(seen: &MissionSeen, farm: &Farm) -> Vec<Mark> {
    let top3: Vec<(u8, &str, u32, u32)> = farm
        .next
        .iter()
        .take(3)
        .enumerate()
        .filter_map(|(idx, s)| {
            let (area, stage) = parse_stage_id(&s.name)?;
            Some(((idx + 1) as u8, s.name.as_str(), area, stage))
        })
        .collect();
    if top3.is_empty() {
        return Vec::new();
    }

    let mut marks = Vec::new();
    for stage in &seen.stages {
        if let Some(&(rank, _, _, _)) = top3.iter().find(|&&(_, name, _, _)| name == stage.name) {
            marks.push(
                Mark::ranked_frame(
                    stage.enter_button,
                    Shape::Slanted,
                    mission_rank_role(rank),
                    rank,
                )
                .with_anchor(Anchor::Middle),
            );
        }
    }
    if let Some(seek) = mission_reached_seek(seen, &top3, Direction::Up) {
        marks.push(seek);
    }
    if let Some(seek) = mission_reached_seek(seen, &top3, Direction::Down) {
        marks.push(seek);
    }
    if let Some(arrow) = mission_reached_arrow(seen.area, &top3, Direction::Left) {
        marks.push(arrow);
    }
    if let Some(arrow) = mission_reached_arrow(seen.area, &top3, Direction::Right) {
        marks.push(arrow);
    }
    marks
}

fn mission_reached_seek(
    seen: &MissionSeen,
    top3: &[(u8, &str, u32, u32)],
    direction: Direction,
) -> Option<Mark> {
    let (min_vis, max_vis) = visible_stage_range(seen)?;
    let mut matching: Vec<(u8, &str, u32)> = Vec::new();
    for &(rank, name, area, stage) in top3 {
        if area != seen.area {
            continue;
        }
        let in_dir = match direction {
            Direction::Up => stage < min_vis,
            Direction::Down => stage > max_vis,
            _ => false,
        };
        if in_dir && !matching.iter().any(|&(_, _, s)| s == stage) {
            matching.push((rank, name, stage));
        }
    }
    let &(best_rank, best_stage, _) = matching.first()?;
    let at = if direction == Direction::Up {
        mission::UP_SEEK_AT
    } else {
        mission::DOWN_SEEK_AT
    };
    Some(
        Mark::seek(
            at,
            direction,
            mission_rank_role(best_rank),
            Some(best_rank),
            best_stage,
            mission_seek_detail(matching.len()),
        )
        .with_anchor(Anchor::Middle),
    )
}

fn mission_reached_arrow(
    current_area: u32,
    top3: &[(u8, &str, u32, u32)],
    direction: Direction,
) -> Option<Mark> {
    let matching: Vec<(u8, &str, u32)> = top3
        .iter()
        .copied()
        .filter_map(|(rank, name, area, _)| {
            let in_dir = match direction {
                Direction::Left => area < current_area,
                Direction::Right => area > current_area,
                _ => false,
            };
            in_dir.then_some((rank, name, area))
        })
        .collect();
    let &(best_rank, best_stage, best_area) = matching.first()?;
    let at = if direction == Direction::Left {
        mission::LEFT_ARROW_AT
    } else {
        mission::RIGHT_ARROW_AT
    };
    let label = mission_arrow_label(Some(best_rank), best_area, best_stage, matching.len());
    Some(
        Mark::arrow(
            at,
            MISSION_ARROW_SIZE,
            direction,
            mission_rank_role(best_rank),
            Some(label),
        )
        .with_anchor(Anchor::Middle),
    )
}

/// Bottom-left placement budget for a 指名手配 (Bounty) Location Select material stock table
/// in 1920x1080 reference coordinates (`Anchor::Middle`).
const BOUNTY_TABLE_INSET_X: f32 = 8.0;
const BOUNTY_TABLE_INSET_Y: f32 = 6.0;
const BOUNTY_TABLE_TOP_MIN_INSET: f32 = 4.0;
/// Minimum horizontal clearance kept left of a card's top-right location name.
const BOUNTY_TITLE_CLEARANCE_X: f32 = 16.0;
/// Preferred and minimum widths of a bounty stock table (`983.5 + 8 + 592 = 1583.5 <= 1600 - 16`).
const BOUNTY_TABLE_MAX_WIDTH: f32 = 592.0;
const BOUNTY_TABLE_MIN_WIDTH: f32 = 320.0;

/// Formats one `HeldCell` into a `StockValue` matching the Work tab's `held_text` and
/// `held_tone` semantics while rendering unread (`None`) counts muted instead of urgent red.
fn stock_value(cell: &HeldCell) -> StockValue {
    let unread = cell.held.is_none();
    let role = if unread {
        Role::Neutral
    } else {
        match view::held_tone(cell.held, cell.need) {
            Some(Tone::Short) => Role::Urgent,
            Some(Tone::Fair) => Role::Recommend,
            Some(Tone::Enough) => Role::Good,
            _ => Role::Neutral,
        }
    };
    StockValue {
        text: view::held_text(cell.held),
        role,
        unread,
    }
}

/// Converts a `BountyRow` into compact `StockRow`s in Work-tab order (ooparts first, then
/// schools with paired BD / tech note counts).
fn bounty_stock_rows(row: &BountyRow) -> Vec<StockRow> {
    let mut rows = Vec::with_capacity(row.ooparts.len() + row.schools.len());
    for tiers in &row.ooparts {
        let icon = tiers
            .iter()
            .rev()
            .flatten()
            .find(|cell| !cell.icon.is_empty())
            .map(|cell| cell.icon.clone());
        let cells = tiers
            .iter()
            .map(|slot| {
                slot.as_ref().map_or(StockCell::Empty, |cell| {
                    StockCell::Single(stock_value(cell))
                })
            })
            .collect();
        rows.push(StockRow { icon, tiers: cells });
    }
    for school in &row.schools {
        let icon = (!school.icon.is_empty()).then(|| school.icon.clone());
        let cells = (0..4)
            .map(|t| {
                let left = school.bd[t].as_ref().map(stock_value);
                let right = school.notes[t].as_ref().map(stock_value);
                if left.is_none() && right.is_none() {
                    StockCell::Empty
                } else {
                    StockCell::Pair { left, right }
                }
            })
            .collect();
        rows.push(StockRow { icon, tiers: cells });
    }
    rows
}

/// Generates Tactical HUD `Mark::StockTable` overlays at the bottom-left of each visible
/// 指名手配 (Bounty) Location Select card that has sufficient unclipped height to render
/// cleanly inside its card without touching the top-right location title or neighboring cards.
pub fn for_bounty(seen: &BountySeen, bounties: &[BountyRow]) -> Vec<Mark> {
    let mut marks = Vec::with_capacity(seen.cards.len());
    for card in &seen.cards {
        let Some(row) = bounties
            .iter()
            .find(|b| view::place_name(&b.name) == card.name)
        else {
            continue;
        };
        let rows = bounty_stock_rows(row);
        if rows.is_empty() {
            continue;
        }
        let panel_h = stock_table_ref_height(rows.len());
        let left = card.area.0 + BOUNTY_TABLE_INSET_X;
        let bottom = card.area.3 - BOUNTY_TABLE_INSET_Y;
        let top = bottom - panel_h;
        let title_guard =
            card.title_left_x.min(bounty::TITLE_SAFE_LEFT_X) - BOUNTY_TITLE_CLEARANCE_X;
        let max_right = title_guard.min(card.area.2 - BOUNTY_TABLE_INSET_X);
        let width = (max_right - left).min(BOUNTY_TABLE_MAX_WIDTH);
        if width < BOUNTY_TABLE_MIN_WIDTH
            || top < card.area.1 + BOUNTY_TABLE_TOP_MIN_INSET
            || top < bounty::VIEWPORT_TOP
        {
            continue;
        }
        marks.push(
            Mark::stock_table((left, bottom), width, Role::Recommend, rows)
                .with_anchor(Anchor::Top),
        );
    }
    marks
}

/// Bottom-left placement budget for a スケジュール (Schedule) Location Select BD / tech note
/// stock table in 1920x1080 reference coordinates (`Anchor::Middle`).
const SCHEDULE_TABLE_INSET_X: f32 = 8.0;
const SCHEDULE_TABLE_INSET_Y: f32 = 6.0;
const SCHEDULE_TABLE_TOP_MIN_INSET: f32 = 4.0;
/// Preferred and minimum widths for the 3-tier (`中級..最上級`) schedule stock table: spans
/// `x = 986..1322`, keeping > 370 px clear of the right `REWARD` divider (`1702`).
const SCHEDULE_TABLE_WIDTH: f32 = 336.0;
const SCHEDULE_TABLE_MIN_WIDTH: f32 = 240.0;

/// Builds one 3-tier (`view::SCHEDULE_TIERS` = 中級・上級・最上級) `StockRow` for either a
/// school's tactical education BDs or tech notes, using the highest-tier icon as row lead.
fn schedule_material_row(tiers: &[Option<HeldCell>; 4]) -> StockRow {
    let icon = tiers
        .iter()
        .rev()
        .flatten()
        .find(|cell| !cell.icon.is_empty())
        .map(|cell| cell.icon.clone());
    let cells = view::SCHEDULE_TIERS
        .map(|t| {
            tiers[t].as_ref().map_or(StockCell::Empty, |cell| {
                StockCell::Single(stock_value(cell))
            })
        })
        .collect();
    StockRow { icon, tiers: cells }
}

/// Generates Tactical HUD `Mark::StockTable` overlays at the bottom-left of each visible
/// school-specific スケジュール (Schedule) Location Select card:
/// - Row 1: that school's BDs (`中級`, `上級`, `最上級`)
/// - Row 2: that school's tech notes (`中級`, `上級`, `最上級`)
///
/// Shared locations (`school == None`, such as `シャーレオフィス` and `D.U.シラトリ区`) and
/// cards clipped too tightly to fit cleanly below the `RANK` + location name band are skipped.
pub fn for_schedule(seen: &ScheduleSeen, schools: &[SchoolMaterials]) -> Vec<Mark> {
    let mut marks = Vec::with_capacity(seen.cards.len());
    for card in &seen.cards {
        let Some(school_name) = card.school else {
            continue;
        };
        let Some(school) = schools.iter().find(|s| s.name == school_name) else {
            continue;
        };
        let rows = vec![
            schedule_material_row(&school.bd),
            schedule_material_row(&school.notes),
        ];
        let panel_h = stock_table_ref_height(rows.len());
        let left = card.area.0 + SCHEDULE_TABLE_INSET_X;
        let bottom = card.area.3 - SCHEDULE_TABLE_INSET_Y;
        let top = bottom - panel_h;

        let top_clipped = card.area.1 <= schedule::VIEWPORT_TOP + 6.0
            && card.area.3 < schedule::VIEWPORT_BOTTOM - 4.0;
        let true_top = if top_clipped {
            card.area.3 - schedule::NOMINAL_CARD_H
        } else {
            card.area.1
        };
        let safe_top = (true_top + schedule::NAME_BAND_BOTTOM_DY)
            .max(card.area.1 + SCHEDULE_TABLE_TOP_MIN_INSET)
            .max(schedule::VIEWPORT_TOP);
        let max_right = (schedule::REWARD_DIVIDER_X - SCHEDULE_TABLE_INSET_X)
            .min(card.area.2 - SCHEDULE_TABLE_INSET_X);
        let width = (max_right - left).min(SCHEDULE_TABLE_WIDTH);
        if width < SCHEDULE_TABLE_MIN_WIDTH || top < safe_top {
            continue;
        }
        marks.push(
            Mark::stock_table_tiers(
                (left, bottom),
                width,
                Role::Recommend,
                view::SCHEDULE_TIERS.start,
                rows,
            )
            .with_anchor(Anchor::Top),
        );
    }
    marks
}

/// Horizontal gap and width of the 4-tier (`初級..最上級`) BD / tech note `Mark::StockTable`
/// placed immediately to the left of the bottom-right 「すべてのスケジュール」 button on the
/// スケジュールを選択 screen (`Anchor::Bottom`, 1920x1080 reference coordinates).
const SCHEDULE_CHOSEN_TABLE_WIDTH: f32 = 368.0;
const SCHEDULE_CHOSEN_BUTTON_GAP_X: f32 = 16.0;

/// Builds a 4-tier (`初級..最上級`) `StockRow` from four optional `HeldCell`s, using the
/// highest-tier non-empty icon as the leading row icon.
fn four_tier_material_row(tiers: [Option<&HeldCell>; 4]) -> StockRow {
    let icon = tiers
        .iter()
        .rev()
        .flatten()
        .find(|cell| !cell.icon.is_empty())
        .map(|cell| cell.icon.clone());
    let cells = tiers
        .into_iter()
        .map(|slot| {
            slot.map_or(StockCell::Empty, |cell| {
                StockCell::Single(stock_value(cell))
            })
        })
        .collect();
    StockRow { icon, tiers: cells }
}

/// Generates the Tactical HUD `Mark::StockTable` overlay immediately to the left of the
/// bottom-right 「すべてのスケジュール」 button on the スケジュールを選択 screen:
/// - Row 1: BD counts across all 4 tiers (`初級`, `中級`, `上級`, `最上級`)
/// - Row 2: Tech note counts across all 4 tiers (`初級`, `中級`, `上級`, `最上級`)
///
/// School locations show that school's BDs and tech notes; shared locations (`school == None`,
/// such as シャーレオフィス and D.U.シラトリ区) show aggregated choice-box totals
/// (`view::box_totals`). Returns an empty vector when the school or choice-box data is missing.
pub fn for_schedule_chosen(
    seen: &ScheduleChosenSeen,
    schools: &[SchoolMaterials],
    skill_boxes: &[SkillBoxes],
) -> Vec<Mark> {
    let rows = if let Some(school_name) = seen.school {
        let Some(school) = schools.iter().find(|s| s.name == school_name) else {
            return Vec::new();
        };
        vec![
            four_tier_material_row(std::array::from_fn(|t| school.bd[t].as_ref())),
            four_tier_material_row(std::array::from_fn(|t| school.notes[t].as_ref())),
        ]
    } else {
        let Some(totals) = view::box_totals(skill_boxes) else {
            return Vec::new();
        };
        vec![
            four_tier_material_row(std::array::from_fn(|t| {
                totals.bd[t].as_ref().map(|b| &b.cell)
            })),
            four_tier_material_row(std::array::from_fn(|t| {
                totals.notes[t].as_ref().map(|b| &b.cell)
            })),
        ]
    };

    let panel_h = stock_table_ref_height(rows.len());
    let button = schedule::ALL_SCHEDULES_BUTTON;
    let left = button.0 - SCHEDULE_CHOSEN_BUTTON_GAP_X - SCHEDULE_CHOSEN_TABLE_WIDTH;
    let bottom = f32::midpoint(button.1, button.3) + panel_h * 0.5;
    vec![
        Mark::stock_table(
            (left, bottom),
            SCHEDULE_CHOSEN_TABLE_WIDTH,
            Role::Recommend,
            rows,
        )
        .with_anchor(Anchor::Bottom),
    ]
}

/// Outward expansion of each rarity-tier grouping border around room cards in the
/// 「すべてのスケジュール」 modal (leaves >= 5 px crisp gap between neighboring borders inside
/// the 12–14 px inter-card gutters).
const SCHEDULE_ROOM_FRAME_PAD: f32 = 1.0;
/// Width and bottom-right insets of the single-tier BD / tech note `Mark::StockTable` tucked
/// inside each rarity group on the 「すべてのスケジュール」 modal (stays clear of room titles
/// and up to 3 student portraits).
const SCHEDULE_ROOM_TABLE_WIDTH: f32 = 114.0;
const SCHEDULE_ROOM_TABLE_INSET_X: f32 = 8.0;
const SCHEDULE_ROOM_TABLE_INSET_Y: f32 = 8.0;

/// Builds a 1-column `StockRow` for a single rarity tier (`tier` in `0..4`), using that exact
/// tier's item icon so the player sees the tier-matched BD or tech note icon beside its count.
fn schedule_room_tier_row(cell: Option<&HeldCell>) -> StockRow {
    match cell {
        Some(item) => StockRow {
            icon: (!item.icon.is_empty()).then(|| item.icon.clone()),
            tiers: vec![StockCell::Single(stock_value(item))],
        },
        None => StockRow {
            icon: None,
            tiers: vec![StockCell::Empty],
        },
    }
}

/// Generates Tactical HUD rarity-tier grouping frames and per-tier BD / tech note stock tables
/// for the 「すべてのスケジュール」 (All Schedules) room dialog:
/// - Cards 1–2 (`slots 0..2`): 初級 (`Role::TierN`, grey) grouped in one border
/// - Card 3 (`slot 2`) & Card 4 (`slot 3`): 中級 (`Role::TierR`, blue) split across the row wrap
///   into two separate borders and two stock tables
/// - Cards 5–6 (`slots 4..6`): 上級 (`Role::TierSr`, yellow/gold) grouped in one border
/// - Cards 7–8 (`slots 6..8`): 最上級 (`Role::TierSsr`, purple) grouped in one border (wrapping
///   Card 7 alone when Card 8 is absent, such as on シャーレオフィス / シャーレ居住区)
///
/// School locations show that school's BD and tech note counts; shared locations (`school == None`)
/// show the aggregated choice-box totals (`view::box_totals`) for each tier.
pub fn for_schedule_rooms(
    seen: &ScheduleRoomsSeen,
    schools: &[SchoolMaterials],
    skill_boxes: &[SkillBoxes],
) -> Vec<Mark> {
    const GROUPS: [(usize, Role, &[usize]); 5] = [
        (0, Role::TierN, &[0, 1]),
        (1, Role::TierR, &[2]),
        (1, Role::TierR, &[3]),
        (2, Role::TierSr, &[4, 5]),
        (3, Role::TierSsr, &[6, 7]),
    ];

    let school = seen
        .school
        .and_then(|name| schools.iter().find(|s| s.name == name));
    let box_totals = seen
        .school
        .is_none()
        .then(|| view::box_totals(skill_boxes))
        .flatten();

    let mut marks = Vec::with_capacity(GROUPS.len() * 2);
    for (tier, role, group_slots) in GROUPS {
        let mut bounds: Option<Area> = None;
        for &slot in group_slots {
            if !seen.slots[slot] {
                continue;
            }
            let Some(card) = schedule::room_card_area(slot) else {
                continue;
            };
            bounds = Some(match bounds {
                None => card,
                Some((l, t, r, b)) => (l.min(card.0), t.min(card.1), r.max(card.2), b.max(card.3)),
            });
        }
        let Some((left, top, right, bottom)) = bounds else {
            continue;
        };

        let frame_area = (
            left - SCHEDULE_ROOM_FRAME_PAD,
            top - SCHEDULE_ROOM_FRAME_PAD,
            right + SCHEDULE_ROOM_FRAME_PAD,
            bottom + SCHEDULE_ROOM_FRAME_PAD,
        );
        marks.push(Mark::frame(frame_area, Shape::Rounded, role).with_anchor(Anchor::Middle));

        let (bd_cell, note_cell) = if let Some(sc) = school {
            (sc.bd[tier].as_ref(), sc.notes[tier].as_ref())
        } else if let Some(totals) = &box_totals {
            (
                totals.bd[tier].as_ref().map(|t| &t.cell),
                totals.notes[tier].as_ref().map(|t| &t.cell),
            )
        } else {
            (None, None)
        };
        if bd_cell.is_none() && note_cell.is_none() {
            continue;
        }
        let rows = vec![
            schedule_room_tier_row(bd_cell),
            schedule_room_tier_row(note_cell),
        ];
        let table_left = right - SCHEDULE_ROOM_TABLE_INSET_X - SCHEDULE_ROOM_TABLE_WIDTH;
        let table_bottom = bottom - SCHEDULE_ROOM_TABLE_INSET_Y;
        marks.push(
            Mark::stock_table_tiers(
                (table_left, table_bottom),
                SCHEDULE_ROOM_TABLE_WIDTH,
                role,
                tier,
                rows,
            )
            .with_anchor(Anchor::Middle),
        );
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    #[test]
    fn viewport_maps_16_by_9_resolutions_proportionally() {
        let fhd = Viewport::new(1920, 1080).expect("1080p viewport is valid");
        assert!(approx(fhd.scale, 1.0), "1080p scale is 1.0: {}", fhd.scale);
        assert_eq!(
            fhd.point((960.0, 540.0), Anchor::Middle),
            (960.0, 540.0),
            "1080p center maps 1:1"
        );

        let qhd = Viewport::new(2560, 1440).expect("1440p viewport is valid");
        let (cx, cy) = qhd.point((960.0, 540.0), Anchor::Middle);
        assert!(
            approx(cx, 1280.0) && approx(cy, 720.0),
            "1440p center maps to (1280, 720), got ({cx}, {cy})"
        );

        let hd = Viewport::new(1280, 720).expect("720p viewport is valid");
        let (nx, ny) = hd.normalized((0.25, 0.5), Anchor::Top);
        assert!(
            approx(nx, 320.0) && approx(ny, 360.0),
            "normalized (0.25, 0.5) on 720p maps to (320, 360), got ({nx}, {ny})"
        );
    }

    #[test]
    fn viewport_respects_anchors_on_4_by_3_aspect_ratio() {
        // 1600x1200 is 4:3: unit = 900.0, scale = 900/1080 = 5/6, vertical spare = 300.0.
        let vp = Viewport::new(1600, 1200).expect("4:3 viewport is valid");
        assert!(
            approx(vp.scale, 900.0 / 1080.0),
            "4:3 scale follows width-derived 16:9 unit: {}",
            vp.scale
        );

        let (tx, ty) = vp.point((960.0, 0.0), Anchor::Top);
        assert!(
            approx(tx, 800.0) && approx(ty, 0.0),
            "top anchor pins y=0 to top edge, got ({tx}, {ty})"
        );

        let (mx, my) = vp.point((960.0, 540.0), Anchor::Middle);
        assert!(
            approx(mx, 800.0) && approx(my, 600.0),
            "middle anchor maps reference center to 4:3 center, got ({mx}, {my})"
        );

        let (bx, by) = vp.point((960.0, 1080.0), Anchor::Bottom);
        assert!(
            approx(bx, 800.0) && approx(by, 1200.0),
            "bottom anchor pins y=1080 to bottom edge, got ({bx}, {by})"
        );

        // Round-trip projection matches reference coordinates.
        let orig = (412.5, 738.0);
        let proj = vp.point(orig, Anchor::Middle);
        let back = vp.unproject(proj, Anchor::Middle);
        assert!(
            approx(back.0, orig.0) && approx(back.1, orig.1),
            "unproject recovers original coordinate: {back:?}"
        );
    }

    #[test]
    fn viewport_rejects_minimized_portrait_and_tiny_surfaces() {
        assert_eq!(Viewport::new(0, 0), None, "minimized 0x0 rejected");
        assert_eq!(Viewport::new(200, 100), None, "too small rejected");
        assert_eq!(Viewport::new(720, 1280), None, "portrait window rejected");
    }

    #[test]
    fn mark_builders_preserve_anchor_and_kind_names() {
        let frame = Mark::ranked_frame((10.0, 20.0, 110.0, 120.0), Shape::Slanted, Role::Urgent, 1)
            .with_anchor(Anchor::Top);
        assert_eq!(frame.kind_name(), "frame", "frame kind name");
        assert!(
            matches!(
                frame,
                Mark::Frame {
                    rank: Some(1),
                    anchor: Anchor::Top,
                    ..
                }
            ),
            "ranked frame keeps rank and anchor"
        );

        let plate = Mark::icon_plate(
            (500.0, 300.0),
            44.0,
            Align::Center,
            Role::Recommend,
            "item_icon_credit",
            "12.5人分",
        );
        assert_eq!(plate.kind_name(), "plate", "plate kind name");

        let list = Mark::list(
            (40.0, 160.0),
            300.0,
            "予約リスト",
            Role::Recommend,
            vec![
                ListItem::new("秘伝ノート", Role::Pick)
                    .with_icon("item_icon_secrettech")
                    .with_detail("x1"),
            ],
        );
        assert_eq!(list.kind_name(), "list", "list kind name");

        let arrow = Mark::arrow(
            (1820.0, 540.0),
            64.0,
            Direction::Right,
            Role::Recommend,
            Some("Area 24 (2件)".to_owned()),
        );
        assert_eq!(arrow.kind_name(), "arrow", "arrow kind name");

        let seek = Mark::seek(
            mission::UP_SEEK_AT,
            Direction::Up,
            Role::Pick,
            Some(1),
            "14-1",
            Some("他1件".to_owned()),
        )
        .with_anchor(Anchor::Top);
        assert_eq!(seek.kind_name(), "seek", "seek kind name");
        assert!(
            matches!(
                seek,
                Mark::Seek {
                    direction: Direction::Up,
                    rank: Some(1),
                    anchor: Anchor::Top,
                    ..
                }
            ),
            "seek builder preserves direction, rank, and anchor"
        );
    }

    fn sample_commission(credits_students: Option<f64>) -> CommissionRow {
        CommissionRow {
            credits_name: "クレジット回収".to_owned(),
            reports_name: "拠点防衛".to_owned(),
            credits: credits_students.map(|n| (n * 10_000_000.0) as u64),
            credits_each: 10_000_000,
            credit_students: credits_students,
            report_tiers: [None, None, None, None],
            report_exp: 0,
            report_about: false,
            exp_each: 1_000_000,
            report_students: 0.0,
        }
    }

    fn sample_orbs(students: f64) -> Enhancement {
        use crate::work::{HeldCell, Raise};
        Enhancement {
            category: "Exp".to_owned(),
            tiers: [
                None,
                None,
                None,
                Some(HeldCell {
                    id: 4,
                    name: "最上級強化珠".to_owned(),
                    icon: TOP_ORB_ICON.to_owned(),
                    held: None,
                    need: None,
                }),
            ],
            raise: Raise {
                exp: (students * 100_000.0) as u64,
                about: false,
                rate: 1.0,
                exp_each: 100_000,
                students,
            },
        }
    }

    #[test]
    fn normal_shop_emits_two_plates_matching_work_tab_calculation_roles_and_icons() {
        assert!(
            crate::icon(CREDIT_ICON).is_some(),
            "credit icon {CREDIT_ICON} resolves via crate::icon"
        );
        assert!(
            crate::icon(TOP_ORB_ICON).is_some(),
            "top enhancement orb icon {TOP_ORB_ICON} resolves via crate::icon"
        );

        let cases = [
            (
                "credits lower than orbs",
                Some(5.94),
                12.39,
                Role::Urgent,
                Role::Good,
            ),
            (
                "orbs lower than credits",
                Some(18.2),
                4.7,
                Role::Good,
                Role::Urgent,
            ),
            ("equal tie", Some(8.0), 8.0, Role::Neutral, Role::Neutral),
            ("unknown credits", None, 9.5, Role::Neutral, Role::Neutral),
        ];

        for (label, credit_n, orb_n, want_credit_role, want_orb_role) in cases {
            let comm = sample_commission(credit_n);
            let orbs = sample_orbs(orb_n);
            let expected_rows = view::normal_item_rows(&comm, Some(&orbs));
            let marks = for_normal_shop(&comm, Some(&orbs));
            assert_eq!(
                marks.len(),
                2,
                "{label}: normal item shop emits exactly two horizontal plates"
            );

            let Mark::Plate {
                at: c_at,
                height: c_h,
                align: c_align,
                role: c_role,
                icon: c_icon,
                text: c_text,
                anchor: c_anchor,
            } = &marks[0]
            else {
                panic!("{label}: first mark must be credit Plate");
            };
            let Mark::Plate {
                at: o_at,
                height: o_h,
                align: o_align,
                role: o_role,
                icon: o_icon,
                text: o_text,
                anchor: o_anchor,
            } = &marks[1]
            else {
                panic!("{label}: second mark must be orb Plate");
            };

            assert_eq!(
                c_text, &expected_rows[0].students,
                "{label}: credit text matches view::normal_item_rows"
            );
            assert_eq!(
                o_text, &expected_rows[1].students,
                "{label}: orb text matches view::normal_item_rows"
            );
            assert_eq!(*c_role, want_credit_role, "{label}: credit role matches");
            assert_eq!(*o_role, want_orb_role, "{label}: orb role matches");
            assert_eq!(
                c_icon.as_deref(),
                Some(CREDIT_ICON),
                "{label}: credit plate carries credit icon"
            );
            assert_eq!(
                o_icon.as_deref(),
                Some(TOP_ORB_ICON),
                "{label}: orb plate carries top enhancement orb icon"
            );
            assert_eq!(
                *c_align,
                Align::Right,
                "{label}: credit plate right-aligned"
            );
            assert_eq!(*o_align, Align::Left, "{label}: orb plate left-aligned");
            assert_eq!(*c_anchor, Anchor::Top, "{label}: credit plate top-anchored");
            assert_eq!(*o_anchor, Anchor::Top, "{label}: orb plate top-anchored");
            assert!(
                approx(c_at.1, o_at.1) && approx(*c_h, *o_h),
                "{label}: plates share identical horizontal band"
            );
            assert!(
                c_at.0 < o_at.0 && o_at.0 < 1345.0,
                "{label}: plates sit side-by-side cleanly left of the filter button (credit_x={}, orb_x={})",
                c_at.0,
                o_at.0
            );
        }
    }

    fn sample_plan_card(
        id: i64,
        name: &str,
        icon: &str,
        coin: usize,
        left: u32,
        reserved: bool,
    ) -> crate::strategy::PlanCard {
        crate::strategy::PlanCard {
            id,
            name: name.to_owned(),
            icon: icon.to_owned(),
            coin,
            left,
            price: Some(100),
            amount: Some(1),
            reserved,
            barred: false,
            held: None,
            eleph: false,
            rarity: None,
        }
    }

    fn sample_month_end_plan_shop() -> PlanShop {
        use crate::strategy::PlanCoin;
        PlanShop {
            name: "総力戦".to_owned(),
            read_at: Some("2026-12-06 10:00:00".to_owned()),
            coins: vec![
                PlanCoin {
                    name: "総力戦コイン".to_owned(),
                    icon: "item_icon_raidcoin".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
                PlanCoin {
                    name: "総力戦レアコイン".to_owned(),
                    icon: "item_icon_raidcoin_high".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
            ],
            cards: vec![
                sample_plan_card(
                    303,
                    "ミドリの神名文字",
                    "item_icon_secretstone_10016",
                    0,
                    0,
                    true,
                ),
                sample_plan_card(
                    101,
                    "最上級戦術教育BD（百鬼夜行）",
                    "item_icon_material_exskill_hyakkiyako_3",
                    0,
                    6,
                    true,
                ),
                sample_plan_card(
                    304,
                    "アズサの神名文字",
                    "item_icon_secretstone_10019",
                    1,
                    0,
                    true,
                ),
                sample_plan_card(
                    101,
                    "最上級戦術教育BD（百鬼夜行）",
                    "item_icon_material_exskill_hyakkiyako_3",
                    1,
                    2,
                    true,
                ),
                sample_plan_card(202, "秘伝ノート", "item_icon_secrettech", 0, 3, true),
                sample_plan_card(
                    404,
                    "初級戦術教育BD（百鬼夜行）",
                    "item_icon_material_exskill_hyakkiyako_0",
                    0,
                    40,
                    false,
                ),
            ],
        }
    }

    type RowSummary<'a> = (&'a str, Role, Option<&'a str>, Option<&'a str>, bool);

    fn summarize_rows(items: &[ListItem]) -> Vec<RowSummary<'_>> {
        items
            .iter()
            .map(|i| {
                (
                    i.label.as_str(),
                    i.role,
                    i.detail.as_deref(),
                    i.coin_icon.as_deref(),
                    i.done,
                )
            })
            .collect()
    }

    fn sample_month_end_inputs() -> (PlanShop, BTreeSet<Reserve>, Vec<VisibleCard>) {
        let res = |id: i64, coin: &str| Reserve {
            shop: "総力戦".to_owned(),
            id,
            coin: coin.to_owned(),
        };
        let reserved = BTreeSet::from([
            res(101, "総力戦コイン"),
            res(101, "総力戦レアコイン"),
            res(202, "総力戦コイン"),
            res(303, "総力戦コイン"),
            res(304, "総力戦レアコイン"),
        ]);
        let vis = |id: i64, coin: &str, left: u32, buy_area: Area| VisibleCard {
            id,
            coin: coin.to_owned(),
            left,
            eleph: false,
            icon_area: (
                buy_area.0,
                buy_area.1 - 160.0,
                buy_area.2,
                buy_area.1 - 28.0,
            ),
            buy_area,
        };
        let visible = vec![
            vis(101, "総力戦コイン", 6, (1625.0, 457.0, 1817.0, 547.0)),
            vis(101, "総力戦レアコイン", 2, (1625.0, 780.0, 1817.0, 870.0)),
            vis(303, "総力戦コイン", 0, (950.0, 780.0, 1142.0, 870.0)),
            vis(404, "総力戦コイン", 40, (950.0, 457.0, 1142.0, 547.0)),
        ];
        (sample_month_end_plan_shop(), reserved, visible)
    }

    #[test]
    fn month_end_shop_renders_left_list_and_visible_purchasable_buy_frames_without_indices_or_arrows()
     {
        let (plan_shop, reserved, visible) = sample_month_end_inputs();
        let marks = for_month_end_shop("総力戦", &[plan_shop], &[], &reserved, &visible);
        assert_eq!(
            marks.len(),
            3,
            "expects 1 reservation list + 2 frames for visible purchasable reserved cards"
        );
        let Mark::List {
            at,
            width,
            title,
            role,
            items,
            anchor,
        } = &marks[0]
        else {
            panic!("first mark must be Mark::List");
        };
        assert_eq!(title, MONTH_END_LIST_TITLE, "list title matches");
        assert_eq!(*role, Role::Recommend, "list panel uses Recommend cyan");
        assert_eq!(*anchor, Anchor::Top, "list anchored to top");
        assert!(
            at.0 > 345.0 && at.0 + width < 936.0,
            "list sits between left menu (345) and product grid (936): x={}..{}",
            at.0,
            at.0 + width
        );
        let expected = [
            (
                "最上級戦術教育BD（百鬼夜行）",
                Role::Urgent,
                Some("あと6回"),
                Some("item_icon_raidcoin"),
                false,
            ),
            (
                "最上級戦術教育BD（百鬼夜行）",
                Role::Urgent,
                Some("あと2回"),
                Some("item_icon_raidcoin_high"),
                false,
            ),
            (
                "秘伝ノート",
                Role::Recommend,
                Some("あと3回"),
                Some("item_icon_raidcoin"),
                false,
            ),
            (
                "ミドリの神名文字",
                Role::Good,
                Some("済"),
                Some("item_icon_raidcoin"),
                true,
            ),
            (
                "アズサの神名文字",
                Role::Good,
                Some("済"),
                Some("item_icon_raidcoin_high"),
                true,
            ),
        ];
        assert_eq!(
            summarize_rows(items),
            expected,
            "unpurchased rows precede done rows in relative order, using coin icons without レア prefix"
        );
        for item in items {
            assert!(
                !item.label.contains("番目")
                    && !item.label.starts_with('#')
                    && !item.detail.as_deref().is_some_and(|d| d.contains("レア")),
                "list rows omit indices and レア text prefix: {:?}",
                (item.label.as_str(), item.detail.as_deref())
            );
        }

        let frames: Vec<_> = marks
            .iter()
            .filter(|m| matches!(m, Mark::Frame { .. }))
            .collect();
        let expected_areas = [
            (1625.0, 457.0, 1817.0, 547.0),
            (1625.0, 780.0, 1817.0, 870.0),
        ];
        assert_eq!(frames.len(), 2, "only 2 visible purchasable cards framed");
        for (frame, want) in frames.iter().zip(expected_areas) {
            assert_eq!(
                **frame,
                Mark::frame(want, Shape::Rounded, Role::Urgent).with_anchor(Anchor::Top),
                "purchase highlight frame uses Rounded/Urgent without index badge"
            );
        }
        assert!(
            !marks.iter().any(|m| matches!(m, Mark::Arrow { .. })),
            "month-end shop must NEVER emit scroll arrows"
        );
    }

    #[test]
    fn month_end_shop_daikessen_uses_eliminate_raid_coin_icons_and_moves_done_last() {
        use crate::strategy::PlanCoin;
        let plan_shop = PlanShop {
            name: "大決戦".to_owned(),
            read_at: Some("2026-12-06 10:00:00".to_owned()),
            coins: vec![
                PlanCoin {
                    name: "大決戦コイン".to_owned(),
                    icon: "item_icon_eliminateraidcoin".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
                PlanCoin {
                    name: "大決戦レアコイン".to_owned(),
                    icon: "item_icon_eliminateraidcoin_high".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
            ],
            cards: vec![
                sample_plan_card(1, "ユズの神名文字", "icon_1", 1, 0, true),
                sample_plan_card(2, "秘伝ノート", "icon_2", 0, 1, true),
                sample_plan_card(3, "最上級BD", "icon_3", 1, 4, true),
                sample_plan_card(4, "セリナの神名文字", "icon_4", 0, 0, true),
            ],
        };
        let marks = for_month_end_shop("大決戦", &[plan_shop], &[], &BTreeSet::new(), &[]);
        let Some(Mark::List { items, .. }) = marks.first() else {
            panic!("大決戦 must emit Mark::List");
        };
        let summary: Vec<(&str, Option<&str>, Option<&str>, bool)> = items
            .iter()
            .map(|i| {
                (
                    i.label.as_str(),
                    i.detail.as_deref(),
                    i.coin_icon.as_deref(),
                    i.done,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "秘伝ノート",
                    Some("あと1回"),
                    Some("item_icon_eliminateraidcoin"),
                    false
                ),
                (
                    "最上級BD",
                    Some("あと4回"),
                    Some("item_icon_eliminateraidcoin_high"),
                    false
                ),
                (
                    "ユズの神名文字",
                    Some("済"),
                    Some("item_icon_eliminateraidcoin_high"),
                    true
                ),
                (
                    "セリナの神名文字",
                    Some("済"),
                    Some("item_icon_eliminateraidcoin"),
                    true
                ),
            ],
            "大決戦 attaches normal/rare coin icons to both unpurchased and done rows without レア prefix"
        );
    }

    #[test]
    fn month_end_shop_single_coin_shops_omit_coin_icons_and_move_done_last() {
        use crate::strategy::PlanCoin;
        for (shop_name, coin_name, coin_icon) in [
            (
                "合同火力演習",
                "合同火力演習コイン",
                "item_icon_timeattackcoin",
            ),
            ("指名手配", "指名手配コイン", "item_icon_chasercoin"),
            ("熟達証書", "熟達証書", "currency_icon_mastercoin"),
        ] {
            let plan_shop = PlanShop {
                name: shop_name.to_owned(),
                read_at: Some("2026-12-06 10:00:00".to_owned()),
                coins: vec![PlanCoin {
                    name: coin_name.to_owned(),
                    icon: coin_icon.to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                }],
                cards: vec![
                    sample_plan_card(1, "済アイテムA", "icon_1", 0, 0, true),
                    sample_plan_card(2, "未購入アイテムB", "icon_2", 0, 5, true),
                    sample_plan_card(3, "済アイテムC", "icon_3", 0, 0, true),
                    sample_plan_card(4, "未購入アイテムD", "icon_4", 0, 2, true),
                ],
            };
            let marks = for_month_end_shop(shop_name, &[plan_shop], &[], &BTreeSet::new(), &[]);
            let Some(Mark::List { items, .. }) = marks.first() else {
                panic!("{shop_name} must emit Mark::List");
            };
            let summary: Vec<(&str, Option<&str>, Option<&str>, bool)> = items
                .iter()
                .map(|i| {
                    (
                        i.label.as_str(),
                        i.detail.as_deref(),
                        i.coin_icon.as_deref(),
                        i.done,
                    )
                })
                .collect();
            assert_eq!(
                summary,
                [
                    ("未購入アイテムB", Some("あと5回"), None, false),
                    ("未購入アイテムD", Some("あと2回"), None, false),
                    ("済アイテムA", Some("済"), None, true),
                    ("済アイテムC", Some("済"), None, true),
                ],
                "{shop_name}: single-coin shop omits coin_icon and moves done items to tail"
            );
        }
    }

    #[test]
    fn month_end_shop_overflow_prioritizes_unpurchased_rows_before_truncating() {
        use crate::strategy::PlanCoin;
        let mut cards = Vec::new();
        // Put 10 done cards BEFORE 15 unpurchased cards (25 total > MONTH_END_MAX_ROWS = 22).
        for i in 0..10 {
            cards.push(sample_plan_card(i, &format!("済{i}"), "icon", 0, 0, true));
        }
        for i in 0..15 {
            cards.push(sample_plan_card(
                100 + i,
                &format!("未{i}"),
                "icon",
                1,
                3,
                true,
            ));
        }
        let plan_shop = PlanShop {
            name: "総力戦".to_owned(),
            read_at: Some("2026-12-06 10:00:00".to_owned()),
            coins: vec![
                PlanCoin {
                    name: "総力戦コイン".to_owned(),
                    icon: "item_icon_raidcoin".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
                PlanCoin {
                    name: "総力戦レアコイン".to_owned(),
                    icon: "item_icon_raidcoin_high".to_owned(),
                    held: None,
                    need: 0,
                    short: false,
                },
            ],
            cards,
        };
        let marks = for_month_end_shop("総力戦", &[plan_shop], &[], &BTreeSet::new(), &[]);
        let Some(Mark::List { items, .. }) = marks.first() else {
            panic!("overflow test must emit Mark::List");
        };
        assert_eq!(
            items.len(),
            MONTH_END_MAX_ROWS,
            "list is capped at MONTH_END_MAX_ROWS"
        );
        for (i, item) in items.iter().enumerate().take(15) {
            assert_eq!(
                item.label,
                format!("未{i}"),
                "all 15 unpurchased rows kept first in original relative order"
            );
            assert!(!item.done, "unpurchased row has done=false");
        }
        for (i, item) in items[15..21].iter().enumerate() {
            assert_eq!(
                item.label,
                format!("済{i}"),
                "remaining slots filled by earliest done rows in original relative order"
            );
            assert!(item.done, "done row has done=true");
        }
        let overflow_row = items.last().expect("overflow summary row present");
        assert_eq!(
            overflow_row.label, "ほか 4 件",
            "overflow summary reports exact omitted count"
        );
        assert_eq!(
            overflow_row.role,
            Role::Neutral,
            "overflow row uses Neutral"
        );
        assert!(!overflow_row.done, "overflow row is not struck through");
        assert_eq!(
            overflow_row.coin_icon, None,
            "overflow row has no coin icon"
        );
    }

    fn sample_fallback_shop_row() -> ShopRow {
        use crate::shop::{CoinRow, GoodRow, OfferRow};
        let offer = |left, coin| {
            Some(OfferRow {
                left,
                price: None,
                shown: None,
                coin,
            })
        };
        ShopRow {
            name: "総力戦".to_owned(),
            read_at: "2026-12-06 10:00:00".to_owned(),
            resets: true,
            coins: vec![
                CoinRow {
                    name: "総力戦コイン".to_owned(),
                    icon: "item_icon_raidcoin".to_owned(),
                    held: None,
                    at: 0,
                },
                CoinRow {
                    name: "総力戦レアコイン".to_owned(),
                    icon: "item_icon_raidcoin_high".to_owned(),
                    held: None,
                    at: 1,
                },
            ],
            goods: vec![
                GoodRow {
                    id: 10,
                    name: "最上級レポート".to_owned(),
                    icon: "item_icon_expitem_3".to_owned(),
                    offers: vec![offer(0, 0), None],
                    sold: true,
                    rarity: None,
                    eleph: false,
                },
                GoodRow {
                    id: 20,
                    name: "上級レポート".to_owned(),
                    icon: "item_icon_expitem_2".to_owned(),
                    offers: vec![None, offer(4, 1)],
                    sold: false,
                    rarity: None,
                    eleph: false,
                },
                GoodRow {
                    id: 30,
                    name: "クレジット".to_owned(),
                    icon: "currency_icon_gold".to_owned(),
                    offers: vec![None, None],
                    sold: false,
                    rarity: None,
                    eleph: false,
                },
            ],
        }
    }

    #[test]
    fn month_end_shop_reserved_fallback_resolves_coin_icons_and_sorts_done_last() {
        let shop_row = sample_fallback_shop_row();
        let reserved = BTreeSet::from([
            Reserve {
                shop: "総力戦".to_owned(),
                id: 10,
                coin: "総力戦コイン".to_owned(),
            },
            Reserve {
                shop: "総力戦".to_owned(),
                id: 20,
                coin: "総力戦レアコイン".to_owned(),
            },
            Reserve {
                shop: "総力戦".to_owned(),
                id: 30,
                coin: "未知コイン".to_owned(),
            },
        ]);
        let visible = vec![VisibleCard {
            id: 10,
            coin: "総力戦コイン".to_owned(),
            left: 0,
            eleph: false,
            icon_area: (950.0, 297.0, 1142.0, 429.0),
            buy_area: (950.0, 457.0, 1142.0, 547.0),
        }];

        // Empty `plan_shops` forces all entries through the `reserved` fallback path.
        let marks = for_month_end_shop("総力戦", &[], &[shop_row], &reserved, &visible);
        let Some(Mark::List { items, .. }) = marks.first() else {
            panic!("reserved fallback must emit Mark::List");
        };
        assert_eq!(
            summarize_rows(items),
            [
                (
                    "上級レポート",
                    Role::Recommend,
                    Some("あと4回"),
                    Some("item_icon_raidcoin_high"),
                    false
                ),
                ("クレジット", Role::Recommend, None, None, false),
                (
                    "最上級レポート",
                    Role::Good,
                    Some("済"),
                    Some("item_icon_raidcoin"),
                    true
                ),
            ],
            "reserved fallback resolves coin icon from ShopRow::coins, handles unknown coin cleanly, and moves done last"
        );
    }

    #[test]
    fn month_end_shop_returns_empty_for_unsupported_shop_or_no_reservations() {
        let visible = vec![VisibleCard {
            id: 101,
            coin: "神名のカケラ".to_owned(),
            left: 20,
            eleph: true,
            icon_area: (950.0, 297.0, 1142.0, 429.0),
            buy_area: (950.0, 457.0, 1142.0, 547.0),
        }];
        let reserved = BTreeSet::from([Reserve {
            shop: "カケラ(文字)".to_owned(),
            id: 101,
            coin: "神名のカケラ".to_owned(),
        }]);
        assert!(
            for_month_end_shop("カケラ(文字)", &[], &[], &reserved, &visible).is_empty(),
            "unsupported shop カケラ(文字) emits no marks"
        );
        assert!(
            for_month_end_shop("総力戦", &[], &[], &BTreeSet::new(), &visible).is_empty(),
            "month-end shop with zero reservations emits no marks"
        );
    }

    fn sample_schools() -> Vec<SchoolRow> {
        vec![
            SchoolRow {
                exp: 10_000,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 1.5,
                share: 0.34,
                first: true,
            },
            SchoolRow {
                exp: 20_000,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 3.99,
                share: 0.33,
                first: false,
            },
            SchoolRow {
                exp: 40_000,
                about: true,
                rate: 1.5,
                exp_each: 10_000,
                students: 6.0,
                share: 0.33,
                first: false,
            },
        ]
    }

    #[test]
    fn for_scrimmage_academy_select_formats_like_work_tab_and_gates_urgent_frame() {
        let schools = sample_schools();
        let cards = crate::scrimmage::ACADEMY_CARDS;

        // Tickets > 0: 3 plates + 1 urgent frame on SchoolRow::first (Trinity).
        let with_tickets = for_scrimmage(
            &ScrimmageSeen {
                screen: ScrimmageScreen::AcademySelect { cards },
                tickets: Some(3),
            },
            &schools,
        );
        assert_eq!(with_tickets.len(), 4);
        assert!(matches!(
            with_tickets[0],
            Mark::Frame {
                area,
                shape: Shape::Rounded,
                role: Role::Urgent,
                anchor: Anchor::Top,
                ..
            } if area == cards[0]
        ));
        let plate_texts: Vec<(&str, Role)> = with_tickets
            .iter()
            .filter_map(|m| match m {
                Mark::Plate { text, role, .. } => Some((text.as_str(), *role)),
                _ => None,
            })
            .collect();
        assert_eq!(
            plate_texts,
            vec![
                ("1.5人分", Role::Urgent),
                ("3.9人分", Role::Neutral),
                ("6.0人分", Role::Neutral),
            ],
            "n人分 plates truncate to tenths and highlight SchoolRow::first"
        );

        // Tickets == 0 or unread: 3 plates only, NO urgent frame.
        for tickets in [Some(0), None] {
            let marks = for_scrimmage(
                &ScrimmageSeen {
                    screen: ScrimmageScreen::AcademySelect { cards },
                    tickets,
                },
                &schools,
            );
            assert_eq!(marks.len(), 3, "tickets={tickets:?} emits 3 plates only");
            assert!(
                marks.iter().all(|m| matches!(m, Mark::Plate { .. })),
                "tickets={tickets:?} must not emit urgent red frame"
            );
        }
    }

    #[test]
    fn for_scrimmage_academy_select_aligns_plates_to_bottom_left_like_commission() {
        let schools = sample_schools();
        let cards = crate::scrimmage::ACADEMY_CARDS;
        let scrimmage_marks = for_scrimmage(
            &ScrimmageSeen {
                screen: ScrimmageScreen::AcademySelect { cards },
                tickets: Some(3),
            },
            &schools,
        );
        let commission_marks = for_commission(
            &CommissionSeen {
                screen: CommissionScreen::RequestSelect {
                    cards: [cards[0], cards[1]],
                    illustrations: [cards[0], cards[1]],
                },
            },
            &sample_commission(Some(5.0)),
        );
        let Mark::Plate {
            at: comm_at,
            height: comm_h,
            align: comm_align,
            anchor: comm_anchor,
            ..
        } = commission_marks[0]
        else {
            panic!("commission RequestSelect must emit Mark::Plate");
        };
        let comm_dx = comm_at.0 - cards[0].0;
        let comm_dy_from_bottom = cards[0].3 - comm_at.1;

        let scrimmage_plates: Vec<_> = scrimmage_marks
            .iter()
            .filter(|m| matches!(m, Mark::Plate { .. }))
            .collect();
        assert_eq!(scrimmage_plates.len(), 3, "expects 3 school plates");
        for (idx, (mark, card)) in scrimmage_plates.iter().zip(cards.iter()).enumerate() {
            let Mark::Plate {
                at,
                height,
                align,
                icon,
                anchor,
                ..
            } = mark
            else {
                unreachable!()
            };
            assert_eq!(
                *align,
                Align::Left,
                "school {idx} plate must be Align::Left"
            );
            assert_eq!(
                *align, comm_align,
                "school {idx} plate align matches commission"
            );
            assert_eq!(
                *anchor, comm_anchor,
                "school {idx} plate anchor matches commission"
            );
            assert!(
                approx(*height, comm_h),
                "school {idx} plate height {height} matches commission {comm_h}"
            );
            assert!(
                approx(at.0 - card.0, comm_dx),
                "school {idx} plate left inset {} matches commission {comm_dx}",
                at.0 - card.0
            );
            assert!(
                approx(card.3 - at.1, comm_dy_from_bottom),
                "school {idx} plate bottom offset {} matches commission {comm_dy_from_bottom}",
                card.3 - at.1
            );
            assert_eq!(*icon, None, "school {idx} plate keeps text-only layout");
        }
    }

    #[test]
    fn for_scrimmage_stage_list_highlights_stage_d_only_with_tickets() {
        let enter_button = (1612.0, 712.0, 1772.0, 830.0);
        let with_tickets = for_scrimmage(
            &ScrimmageSeen {
                screen: ScrimmageScreen::StageList { enter_button },
                tickets: Some(6),
            },
            &[],
        );
        assert_eq!(
            with_tickets,
            vec![Mark::frame(enter_button, Shape::Slanted, Role::Urgent).with_anchor(Anchor::Top)]
        );
        for tickets in [Some(0), None] {
            let marks = for_scrimmage(
                &ScrimmageSeen {
                    screen: ScrimmageScreen::StageList { enter_button },
                    tickets,
                },
                &[],
            );
            assert_eq!(
                marks,
                Vec::new(),
                "StageList with tickets={tickets:?} must emit no marks"
            );
        }
    }

    #[test]
    fn for_commission_request_select_matches_work_tab_values_roles_and_icons() {
        assert!(
            crate::icon(TOP_REPORT_ICON).is_some(),
            "top report icon {TOP_REPORT_ICON} resolves via crate::icon"
        );
        assert!(
            crate::icon(CREDIT_ICON).is_some(),
            "credit icon {CREDIT_ICON} resolves via crate::icon"
        );

        let seen = CommissionSeen {
            screen: CommissionScreen::RequestSelect {
                cards: crate::commission::REQUEST_CARDS,
                illustrations: crate::commission::REQUEST_ILLUSTRATIONS,
            },
        };

        let cases = [
            (
                "reports fewer than credits",
                3.49,
                Some(9.21),
                Role::Warn,
                Role::Good,
            ),
            (
                "credits fewer than reports",
                11.8,
                Some(4.15),
                Role::Good,
                Role::Warn,
            ),
            ("tie", 7.0, Some(7.0), Role::Neutral, Role::Neutral),
            ("credits unknown", 6.5, None, Role::Neutral, Role::Neutral),
        ];

        for (label, rep_n, cred_n, want_rep_role, want_cred_role) in cases {
            let mut comm = sample_commission(cred_n);
            comm.report_students = rep_n;
            comm.report_exp = (rep_n * 1_000_000.0) as u64;
            let expected = view::commission_rows(&comm);
            let marks = for_commission(&seen, &comm);
            assert_eq!(marks.len(), 2, "{label}: emits 2 icon plates");

            let Mark::Plate {
                icon: r_icon,
                text: r_text,
                role: r_role,
                align: r_align,
                ..
            } = &marks[0]
            else {
                panic!("{label}: first mark must be report plate");
            };
            let Mark::Plate {
                icon: c_icon,
                text: c_text,
                role: c_role,
                align: c_align,
                ..
            } = &marks[1]
            else {
                panic!("{label}: second mark must be credit plate");
            };
            assert_eq!(
                r_icon.as_deref(),
                Some(TOP_REPORT_ICON),
                "{label}: report icon"
            );
            assert_eq!(c_icon.as_deref(), Some(CREDIT_ICON), "{label}: credit icon");
            assert_eq!(r_text, &expected[0].students, "{label}: report n人分");
            assert_eq!(c_text, &expected[1].students, "{label}: credit n人分");
            assert_eq!(*r_role, want_rep_role, "{label}: report role");
            assert_eq!(*c_role, want_cred_role, "{label}: credit role");
            assert_eq!(*r_align, Align::Left, "{label}: report align");
            assert_eq!(*c_align, Align::Left, "{label}: credit align");
        }
    }

    #[test]
    fn for_commission_stage_select_frames_stage_14_only_when_visible() {
        let enter_button = (1612.0, 712.0, 1772.0, 830.0);
        let comm = sample_commission(Some(5.0));

        let visible = for_commission(
            &CommissionSeen {
                screen: CommissionScreen::StageSelect {
                    stage_14_enter: Some(enter_button),
                },
            },
            &comm,
        );
        assert_eq!(
            visible,
            vec![Mark::frame(enter_button, Shape::Slanted, Role::Urgent).with_anchor(Anchor::Top)]
        );

        let scrolled_out = for_commission(
            &CommissionSeen {
                screen: CommissionScreen::StageSelect {
                    stage_14_enter: None,
                },
            },
            &comm,
        );
        assert!(
            scrolled_out.is_empty(),
            "no frame when Stage 14 is off-screen"
        );
    }

    fn sample_mission_stages(area: u32, stages: &[u32]) -> Vec<mission::VisibleStage> {
        stages
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let y0 = 374.0 + i as f32 * 148.0;
                mission::VisibleStage {
                    area,
                    stage: s,
                    name: format!("{area}-{s}"),
                    enter_button: (1596.0, y0, 1755.0, y0 + 95.0),
                }
            })
            .collect()
    }

    #[test]
    fn for_mission_unmet_highlights_all_visible_needed_stages_and_other_area_arrows() {
        use crate::work::{Farm, FarmStage};

        let visible = sample_mission_stages(28, &[1, 2, 3, 4]);
        let seen = MissionSeen {
            area: 28,
            tab: MissionTab::Normal,
            stages: visible.clone(),
        };
        let farm = Farm {
            multiplier: 2,
            runs: 30,
            ap: 300,
            stages: vec![
                FarmStage {
                    name: "25-2".to_owned(),
                    runs: 5,
                    ap: 50,
                    slots: vec!["帽子".to_owned()],
                },
                FarmStage {
                    name: "26-1".to_owned(),
                    runs: 5,
                    ap: 50,
                    slots: vec!["手袋".to_owned()],
                },
                FarmStage {
                    name: "28-2".to_owned(),
                    runs: 8,
                    ap: 80,
                    slots: vec!["靴".to_owned()],
                },
                FarmStage {
                    name: "28-4".to_owned(),
                    runs: 7,
                    ap: 70,
                    slots: vec!["時計".to_owned()],
                },
                FarmStage {
                    name: "29-3".to_owned(),
                    runs: 5,
                    ap: 50,
                    slots: vec!["バッグ".to_owned()],
                },
            ],
            next: Vec::new(),
        };

        let marks = for_mission(&seen, Some(&farm), &[], true, &[]);
        assert_eq!(
            marks.len(),
            4,
            "2 visible needed stage frames (28-2, 28-4) + < arrow + > arrow"
        );
        assert_eq!(
            marks[0],
            Mark::frame(visible[1].enter_button, Shape::Slanted, Role::Urgent)
                .with_anchor(Anchor::Middle)
        );
        assert_eq!(
            marks[1],
            Mark::frame(visible[3].enter_button, Shape::Slanted, Role::Urgent)
                .with_anchor(Anchor::Middle)
        );
        assert_eq!(
            marks[2],
            Mark::arrow(
                mission::LEFT_ARROW_AT,
                MISSION_ARROW_SIZE,
                Direction::Left,
                Role::Urgent,
                Some("Area 26 (26-1 など)".to_owned()),
            )
            .with_anchor(Anchor::Middle)
        );
        assert_eq!(
            marks[3],
            Mark::arrow(
                mission::RIGHT_ARROW_AT,
                MISSION_ARROW_SIZE,
                Direction::Right,
                Role::Urgent,
                Some("Area 29 (29-3)".to_owned()),
            )
            .with_anchor(Anchor::Middle)
        );
    }

    #[test]
    fn for_mission_reached_highlights_top3_with_ranks_and_direction_arrows() {
        use crate::work::{Farm, NextStage};

        let visible = sample_mission_stages(28, &[1, 2, 3, 4]);
        let seen = MissionSeen {
            area: 28,
            tab: MissionTab::Normal,
            stages: visible.clone(),
        };
        let farm = Farm {
            multiplier: 2,
            runs: 0,
            ap: 0,
            stages: Vec::new(),
            next: vec![
                NextStage {
                    name: "28-3".to_owned(),
                    slots: vec!["帽子".to_owned()],
                },
                NextStage {
                    name: "29-1".to_owned(),
                    slots: vec!["靴".to_owned()],
                },
                NextStage {
                    name: "28-1".to_owned(),
                    slots: vec!["手袋".to_owned()],
                },
                // 4th entry must be ignored (Top 3 only).
                NextStage {
                    name: "28-4".to_owned(),
                    slots: vec!["時計".to_owned()],
                },
            ],
        };

        let marks = for_mission(&seen, Some(&farm), &[], true, &[]);
        assert_eq!(marks.len(), 3, "#3 28-1, #1 28-3, and > arrow for #2 29-1");
        assert_eq!(
            marks[0],
            Mark::ranked_frame(visible[0].enter_button, Shape::Slanted, Role::Good, 3)
                .with_anchor(Anchor::Middle)
        );
        assert_eq!(
            marks[1],
            Mark::ranked_frame(visible[2].enter_button, Shape::Slanted, Role::Pick, 1)
                .with_anchor(Anchor::Middle)
        );
        assert_eq!(
            marks[2],
            Mark::arrow(
                mission::RIGHT_ARROW_AT,
                MISSION_ARROW_SIZE,
                Direction::Right,
                Role::Warn,
                Some("#2 29-1".to_owned()),
            )
            .with_anchor(Anchor::Middle)
        );
    }

    #[test]
    fn for_mission_all_targets_in_current_area_emits_no_arrows_and_hard_tab_emits_nothing() {
        use crate::work::{Farm, FarmStage, NextStage};

        let visible = sample_mission_stages(28, &[1, 2, 3]);
        let normal_seen = MissionSeen {
            area: 28,
            tab: MissionTab::Normal,
            stages: visible.clone(),
        };
        let hard_seen = MissionSeen {
            area: 28,
            tab: MissionTab::Hard,
            stages: visible.clone(),
        };
        let farm = Farm {
            multiplier: 2,
            runs: 5,
            ap: 50,
            stages: vec![FarmStage {
                name: "28-2".to_owned(),
                runs: 5,
                ap: 50,
                slots: vec!["帽子".to_owned()],
            }],
            next: vec![NextStage {
                name: "28-1".to_owned(),
                slots: vec!["靴".to_owned()],
            }],
        };

        let normal_marks = for_mission(&normal_seen, Some(&farm), &[], true, &[]);
        assert_eq!(
            normal_marks,
            vec![
                Mark::frame(visible[1].enter_button, Shape::Slanted, Role::Urgent)
                    .with_anchor(Anchor::Middle)
            ],
            "no arrows when all targets are in current area"
        );
        assert_eq!(
            for_mission(&hard_seen, Some(&farm), &[], true, &[]),
            Vec::new(),
            "Hard tab with no equipment/hard-reservation data produces empty marks"
        );
        assert_eq!(
            for_mission(&normal_seen, None, &[], true, &[]),
            Vec::new(),
            "missing farm plan with no equipment/hard-reservation data produces empty marks"
        );
    }

    fn sample_unmet_farm(names: &[&str]) -> Farm {
        use crate::work::FarmStage;
        Farm {
            multiplier: 2,
            runs: 10,
            ap: 100,
            stages: names
                .iter()
                .map(|&name| FarmStage {
                    name: name.to_owned(),
                    runs: 5,
                    ap: 50,
                    slots: vec!["帽子".to_owned()],
                })
                .collect(),
            next: Vec::new(),
        }
    }

    fn sample_reached_farm(names: &[&str]) -> Farm {
        use crate::work::NextStage;
        Farm {
            multiplier: 2,
            runs: 0,
            ap: 0,
            stages: Vec::new(),
            next: names
                .iter()
                .map(|&name| NextStage {
                    name: name.to_owned(),
                    slots: vec!["靴".to_owned()],
                })
                .collect(),
        }
    }

    #[test]
    fn for_mission_unmet_emits_up_or_down_scroll_seek() {
        let seen_mid = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[2, 3, 4]),
        };
        let up_only = for_mission(
            &seen_mid,
            Some(&sample_unmet_farm(&["14-1", "14-3"])),
            &[],
            true,
            &[],
        );
        assert_eq!(
            up_only,
            vec![
                Mark::frame(
                    seen_mid.stages[1].enter_button,
                    Shape::Slanted,
                    Role::Urgent,
                )
                .with_anchor(Anchor::Middle),
                Mark::seek(
                    mission::UP_SEEK_AT,
                    Direction::Up,
                    Role::Urgent,
                    None,
                    "14-1",
                    None,
                )
                .with_anchor(Anchor::Middle),
            ],
            "unmet single stage above emits Up seek without detail pill"
        );

        let down_only = for_mission(
            &seen_mid,
            Some(&sample_unmet_farm(&["14-5"])),
            &[],
            true,
            &[],
        );
        assert_eq!(
            down_only,
            vec![
                Mark::seek(
                    mission::DOWN_SEEK_AT,
                    Direction::Down,
                    Role::Urgent,
                    None,
                    "14-5",
                    None,
                )
                .with_anchor(Anchor::Middle),
            ],
            "unmet single stage below emits Down seek"
        );
    }

    #[test]
    fn for_mission_unmet_emits_both_scroll_seeks_with_area_arrows() {
        let seen_narrow = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[3, 4]),
        };
        let both = for_mission(
            &seen_narrow,
            Some(&sample_unmet_farm(&[
                "12-2", "14-1", "14-2", "14-3", "14-5", "14-6", "16-1",
            ])),
            &[],
            true,
            &[],
        );
        assert_eq!(
            both,
            vec![
                Mark::frame(
                    seen_narrow.stages[0].enter_button,
                    Shape::Slanted,
                    Role::Urgent,
                )
                .with_anchor(Anchor::Middle),
                Mark::seek(
                    mission::UP_SEEK_AT,
                    Direction::Up,
                    Role::Urgent,
                    None,
                    "14-2",
                    Some("他1件".to_owned()),
                )
                .with_anchor(Anchor::Middle),
                Mark::seek(
                    mission::DOWN_SEEK_AT,
                    Direction::Down,
                    Role::Urgent,
                    None,
                    "14-5",
                    Some("他1件".to_owned()),
                )
                .with_anchor(Anchor::Middle),
                Mark::arrow(
                    mission::LEFT_ARROW_AT,
                    MISSION_ARROW_SIZE,
                    Direction::Left,
                    Role::Urgent,
                    Some("Area 12 (12-2)".to_owned()),
                )
                .with_anchor(Anchor::Middle),
                Mark::arrow(
                    mission::RIGHT_ARROW_AT,
                    MISSION_ARROW_SIZE,
                    Direction::Right,
                    Role::Urgent,
                    Some("Area 16 (16-1)".to_owned()),
                )
                .with_anchor(Anchor::Middle),
            ],
            "unmet multiple off-screen targets emit nearest stage + count in both directions alongside area arrows"
        );
    }

    #[test]
    fn for_mission_reached_emits_ranked_scroll_seeks_and_ignores_fourth_entry() {
        // Visible 14-3..14-4: #1 14-1 (above), #2 14-5 (below), #3 14-2 (above), #4 14-6 (ignored).
        let seen = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[3, 4]),
        };
        let marks = for_mission(
            &seen,
            Some(&sample_reached_farm(&["14-1", "14-5", "14-2", "14-6"])),
            &[],
            true,
            &[],
        );
        assert_eq!(
            marks,
            vec![
                Mark::seek(
                    mission::UP_SEEK_AT,
                    Direction::Up,
                    Role::Pick,
                    Some(1),
                    "14-1",
                    Some("他1件".to_owned()),
                )
                .with_anchor(Anchor::Middle),
                Mark::seek(
                    mission::DOWN_SEEK_AT,
                    Direction::Down,
                    Role::Warn,
                    Some(2),
                    "14-5",
                    None,
                )
                .with_anchor(Anchor::Middle),
            ],
            "reached Top 3 picks highest rank per direction, carries rank role, and ignores 4th entry"
        );

        let seen_mid = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[2, 3, 4]),
        };
        let mixed = for_mission(
            &seen_mid,
            Some(&sample_reached_farm(&["11-2", "14-3", "14-5"])),
            &[],
            true,
            &[],
        );
        assert_eq!(
            mixed,
            vec![
                Mark::ranked_frame(
                    seen_mid.stages[1].enter_button,
                    Shape::Slanted,
                    Role::Warn,
                    2,
                )
                .with_anchor(Anchor::Middle),
                Mark::seek(
                    mission::DOWN_SEEK_AT,
                    Direction::Down,
                    Role::Good,
                    Some(3),
                    "14-5",
                    None,
                )
                .with_anchor(Anchor::Middle),
                Mark::arrow(
                    mission::LEFT_ARROW_AT,
                    MISSION_ARROW_SIZE,
                    Direction::Left,
                    Role::Pick,
                    Some("#1 11-2".to_owned()),
                )
                .with_anchor(Anchor::Middle),
            ],
            "reached Top 3 combines visible ranked frame, Down seek (#3 Good), and Left arrow (#1 Pick)"
        );
    }

    #[test]
    fn for_mission_omits_scroll_seeks_when_empty_visible_all_visible_other_area_or_hard_tab() {
        let unmet_farm = sample_unmet_farm(&["14-1", "15-1"]);
        let reached_farm = sample_reached_farm(&["14-1", "15-1"]);

        let empty_seen = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: Vec::new(),
        };
        for farm in [&unmet_farm, &reached_farm] {
            let marks = for_mission(&empty_seen, Some(farm), &[], true, &[]);
            assert!(
                !marks.iter().any(|m| matches!(m, Mark::Seek { .. })),
                "empty visible stages must never emit vertical seek marks"
            );
            assert!(
                marks.iter().any(|m| matches!(
                    m,
                    Mark::Arrow {
                        direction: Direction::Right,
                        ..
                    }
                )),
                "empty visible stages still keeps other-area arrow"
            );
        }

        let normal_seen = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[2, 3, 4]),
        };
        let other_marks = for_mission(
            &normal_seen,
            Some(&sample_unmet_farm(&["12-1"])),
            &[],
            true,
            &[],
        );
        assert!(
            !other_marks.iter().any(|m| matches!(m, Mark::Seek { .. })),
            "other-area-only targets must not emit vertical seeks"
        );

        let hard_seen = MissionSeen {
            area: 14,
            tab: MissionTab::Hard,
            stages: sample_mission_stages(14, &[2, 3, 4]),
        };
        assert_eq!(
            for_mission(&hard_seen, Some(&unmet_farm), &[], true, &[]),
            Vec::new(),
            "Hard tab unmet emits no stage marks"
        );
        assert_eq!(
            for_mission(&hard_seen, Some(&reached_farm), &[], true, &[]),
            Vec::new(),
            "Hard tab reached emits no stage marks"
        );

        let gapped_seen = MissionSeen {
            area: 14,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(14, &[2, 4]),
        };
        assert!(
            !for_mission(
                &gapped_seen,
                Some(&sample_unmet_farm(&["14-3"])),
                &[],
                true,
                &[]
            )
            .iter()
            .any(|m| matches!(m, Mark::Seek { .. })),
            "target stage within [min_visible, max_visible] must not emit vertical seek"
        );
    }

    fn held_cell(
        id: i64,
        icon: &str,
        held: Option<crate::quantity::Count>,
        need: Option<u64>,
    ) -> HeldCell {
        HeldCell {
            id,
            name: format!("item-{id}"),
            icon: icon.to_owned(),
            held,
            need,
        }
    }

    fn sample_bounty_row(name: &str, school_count: usize) -> BountyRow {
        use crate::{kinds::SchoolMaterials, quantity::Count};
        let oopart = |base: i64, icon: &str, spec: [(Option<Count>, Option<u64>); 4]| {
            std::array::from_fn(|t| {
                Some(held_cell(
                    base + t as i64,
                    &format!("{icon}_{t}"),
                    spec[t].0,
                    spec[t].1,
                ))
            })
        };
        let ooparts = vec![
            oopart(
                1,
                "item_icon_material_phaistos",
                [
                    (None, Some(700)),
                    (Some(Count::Exact(0)), Some(260)),
                    (Some(Count::Exact(35)), Some(25)),
                    (Some(Count::Thousands(12)), Some(45)),
                ],
            ),
            oopart(
                5,
                "item_icon_material_mandragora",
                [
                    (Some(Count::Exact(9999)), None),
                    (Some(Count::Exact(50)), Some(260)),
                    (Some(Count::Exact(80)), Some(28)),
                    (Some(Count::Exact(30)), Some(45)),
                ],
            ),
        ];
        let bd_spec = [
            (Some(Count::Exact(0)), Some(30)),
            (Some(Count::Exact(40)), Some(30)),
            (Some(Count::Exact(100)), Some(30)),
            (None, Some(8)),
        ];
        let note_spec = [
            (Some(Count::Exact(1024)), Some(75)),
            (Some(Count::Exact(100)), Some(75)),
            (Some(Count::Exact(10)), Some(75)),
            (Some(Count::Thousands(15)), Some(60)),
        ];
        let schools = (0..school_count)
            .map(|i| SchoolMaterials {
                name: format!("school-{i}"),
                icon: "school_icon_gehenna".to_owned(),
                bd: std::array::from_fn(|t| {
                    Some(held_cell(
                        100 + i as i64 * 10 + t as i64,
                        "bd",
                        bd_spec[t].0,
                        bd_spec[t].1,
                    ))
                }),
                notes: std::array::from_fn(|t| {
                    Some(held_cell(
                        200 + i as i64 * 10 + t as i64,
                        "note",
                        note_spec[t].0,
                        note_spec[t].1,
                    ))
                }),
            })
            .collect();
        BountyRow {
            name: format!("指名手配：{name}"),
            ooparts,
            schools,
        }
    }

    #[test]
    fn for_bounty_emits_bottom_left_tables_and_skips_clipped_slivers() {
        let bounties = vec![
            sample_bounty_row("ハイウェイ", 2),
            sample_bounty_row("道路", 3),
            sample_bounty_row("屋敷", 3),
        ];
        let seen = BountySeen {
            cards: vec![
                bounty::LocationCard {
                    index: 0,
                    name: "ハイウェイ",
                    area: (983.5, 233.0, 1860.5, 404.5),
                    title_left_x: 1608.0,
                },
                bounty::LocationCard {
                    index: 3,
                    name: "道路",
                    area: (983.5, 784.0, 1860.5, 955.5),
                    title_left_x: 1735.0,
                },
                bounty::LocationCard {
                    index: 4,
                    name: "屋敷",
                    area: (983.5, 968.0, 1860.5, 1035.0),
                    title_left_x: 1735.0,
                },
            ],
        };
        let marks = for_bounty(&seen, &bounties);
        assert_eq!(marks.len(), 2, "clipped 屋敷 sliver must be skipped");
        assert_eq!(marks[0].kind_name(), "stock_table");

        let Mark::StockTable {
            bottom_left: (hl, hb),
            width: hw,
            rows: hrows,
            anchor: ha,
            ..
        } = &marks[0]
        else {
            panic!("expected StockTable for ハイウェイ");
        };
        assert_eq!(*ha, Anchor::Top);
        assert_eq!(hrows.len(), 4);
        assert!(hl + hw <= 1608.0 - BOUNTY_TITLE_CLEARANCE_X);
        assert!(hb - stock_table_ref_height(hrows.len()) >= 233.0 + BOUNTY_TABLE_TOP_MIN_INSET);

        let Mark::StockTable {
            bottom_left: (dl, db),
            width: dw,
            rows: drows,
            ..
        } = &marks[1]
        else {
            panic!("expected StockTable for 道路");
        };
        assert_eq!(drows.len(), 5);
        assert!(dl + dw < 1600.0);
        assert!(db - stock_table_ref_height(drows.len()) >= 784.0 + BOUNTY_TABLE_TOP_MIN_INSET);
    }

    #[test]
    fn for_bounty_formats_unread_zero_thousands_and_tones() {
        let bounties = vec![sample_bounty_row("ハイウェイ", 2)];
        let seen = BountySeen {
            cards: vec![bounty::LocationCard {
                index: 0,
                name: "ハイウェイ",
                area: (983.5, 233.0, 1860.5, 404.5),
                title_left_x: 1608.0,
            }],
        };
        let marks = for_bounty(&seen, &bounties);
        let Mark::StockTable { rows, .. } = &marks[0] else {
            panic!("expected StockTable");
        };
        assert_eq!(
            rows[0].tiers,
            [
                StockCell::Single(StockValue {
                    text: "—".to_owned(),
                    role: Role::Neutral,
                    unread: true,
                }),
                StockCell::Single(StockValue {
                    text: "0".to_owned(),
                    role: Role::Urgent,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "35".to_owned(),
                    role: Role::Recommend,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "12K".to_owned(),
                    role: Role::Good,
                    unread: false,
                }),
            ]
        );
        assert_eq!(
            rows[1].tiers[0],
            StockCell::Single(StockValue {
                text: "9,999".to_owned(),
                role: Role::Neutral,
                unread: false,
            })
        );
        assert_eq!(
            rows[0].icon.as_deref(),
            Some("item_icon_material_phaistos_3")
        );
        assert_eq!(rows[2].icon.as_deref(), Some("school_icon_gehenna"));
    }

    fn sample_schedule_school(name: &str, key: &str) -> SchoolMaterials {
        use crate::quantity::Count;
        let mk = |id: i64, icon: String, held: Option<Count>, need: Option<u64>| {
            Some(HeldCell {
                id,
                name: String::new(),
                icon,
                held,
                need,
            })
        };
        SchoolMaterials {
            name: name.to_owned(),
            icon: format!("school_icon_{key}"),
            bd: [
                mk(
                    1,
                    format!("item_icon_material_exskill_{key}_0"),
                    Some(Count::Exact(999)),
                    Some(12),
                ),
                mk(
                    2,
                    format!("item_icon_material_exskill_{key}_1"),
                    None,
                    Some(18),
                ),
                mk(
                    3,
                    format!("item_icon_material_exskill_{key}_2"),
                    Some(Count::Exact(0)),
                    Some(30),
                ),
                mk(
                    4,
                    format!("item_icon_material_exskill_{key}_3"),
                    Some(Count::Exact(14)),
                    Some(10),
                ),
            ],
            notes: [
                mk(
                    11,
                    format!("item_icon_skillbook_{key}_0"),
                    Some(Count::Exact(888)),
                    Some(25),
                ),
                mk(
                    12,
                    format!("item_icon_skillbook_{key}_1"),
                    Some(Count::Exact(9_999)),
                    Some(30),
                ),
                mk(
                    13,
                    format!("item_icon_skillbook_{key}_2"),
                    Some(Count::Thousands(12)),
                    Some(45),
                ),
                mk(
                    14,
                    format!("item_icon_skillbook_{key}_3"),
                    Some(Count::Exact(24)),
                    Some(30),
                ),
            ],
        }
    }

    #[test]
    fn for_schedule_emits_two_row_bd_then_notes_tables_only_for_school_cards() {
        let schools = vec![
            sample_schedule_school("ゲヘナ", "gehenna"),
            sample_schedule_school("アビドス", "abydos"),
            sample_schedule_school("トリニティ", "trinity"),
        ];
        let seen = ScheduleSeen {
            cards: vec![
                schedule::ScheduleCard {
                    index: 0,
                    name: "シャーレオフィス",
                    school: None,
                    area: (978.0, 209.0, 1850.0, 357.0),
                },
                schedule::ScheduleCard {
                    index: 2,
                    name: "ゲヘナ学園・中央区",
                    school: Some("ゲヘナ"),
                    area: (978.0, 526.0, 1850.0, 674.5),
                },
                schedule::ScheduleCard {
                    index: 3,
                    name: "アビドス高等学校",
                    school: Some("アビドス"),
                    area: (978.0, 685.0, 1850.0, 833.5),
                },
                // Bottom-clipped sliver too short to fit below RANK + location name band.
                schedule::ScheduleCard {
                    index: 5,
                    name: "トリニティ・スクエア",
                    school: Some("トリニティ"),
                    area: (978.0, 960.0, 1850.0, 1028.0),
                },
            ],
        };
        let marks = for_schedule(&seen, &schools);
        assert_eq!(
            marks.len(),
            2,
            "shared area and clipped sliver must be skipped"
        );

        let Mark::StockTable {
            bottom_left: (gl, gb),
            width: gw,
            tier_start,
            rows,
            anchor,
            ..
        } = &marks[0]
        else {
            panic!("expected StockTable for ゲヘナ");
        };
        assert_eq!(*anchor, Anchor::Top);
        assert_eq!(*tier_start, 1, "schedule tables start at 中級 (tier 1)");
        assert_eq!(rows.len(), 2, "row 1 = BD, row 2 = tech notes");
        assert_eq!(
            rows[0].icon.as_deref(),
            Some("item_icon_material_exskill_gehenna_3")
        );
        assert_eq!(
            rows[1].icon.as_deref(),
            Some("item_icon_skillbook_gehenna_3")
        );
        // Must sit strictly below the card's RANK + location name band and left of REWARD divider.
        assert!(gb - stock_table_ref_height(rows.len()) >= 526.0 + schedule::NAME_BAND_BOTTOM_DY);
        assert!(gl + gw <= schedule::REWARD_DIVIDER_X - SCHEDULE_TABLE_INSET_X);
    }

    #[test]
    fn for_schedule_formats_mid_to_top_tiers_unread_zero_thousands_and_tones() {
        let schools = vec![sample_schedule_school("ゲヘナ", "gehenna")];
        let seen = ScheduleSeen {
            cards: vec![schedule::ScheduleCard {
                index: 2,
                name: "ゲヘナ学園・中央区",
                school: Some("ゲヘナ"),
                area: (978.0, 526.0, 1850.0, 674.5),
            }],
        };
        let marks = for_schedule(&seen, &schools);
        let Mark::StockTable { rows, .. } = &marks[0] else {
            panic!("expected StockTable for ゲヘナ");
        };
        let cell = |text: &str, role: Role, unread: bool| {
            StockCell::Single(StockValue {
                text: text.to_owned(),
                role,
                unread,
            })
        };
        assert_eq!(
            rows[0].tiers,
            vec![
                cell("—", Role::Neutral, true),
                cell("0", Role::Urgent, false),
                cell("14", Role::Recommend, false),
            ]
        );
        assert_eq!(
            rows[1].tiers,
            vec![
                cell("9,999", Role::Good, false),
                cell("12K", Role::Good, false),
                cell("24", Role::Urgent, false),
            ]
        );
    }

    #[test]
    fn for_schedule_keeps_top_clipped_school_card_when_lower_body_fits_table() {
        let schools = vec![sample_schedule_school("ゲヘナ", "gehenna")];
        // Card scrolled 60 px past VIEWPORT_TOP: visible y = 205..293.5 (88.5 px visible),
        // true_top = 145.0, name band ends at 199.0 < 205.0, table height 60 px fits cleanly.
        let seen = ScheduleSeen {
            cards: vec![schedule::ScheduleCard {
                index: 2,
                name: "ゲヘナ学園・中央区",
                school: Some("ゲヘナ"),
                area: (978.0, 205.0, 1850.0, 293.5),
            }],
        };
        let marks = for_schedule(&seen, &schools);
        assert_eq!(
            marks.len(),
            1,
            "top-clipped card with >= 70 px lower body keeps its table"
        );
        // Scrolled further so only 50 px remains (< 60 px table height): must skip.
        let tight = ScheduleSeen {
            cards: vec![schedule::ScheduleCard {
                index: 2,
                name: "ゲヘナ学園・中央区",
                school: Some("ゲヘナ"),
                area: (978.0, 205.0, 1850.0, 255.0),
            }],
        };
        assert_eq!(for_schedule(&tight, &schools), Vec::new());
    }

    fn sample_skill_boxes() -> Vec<SkillBoxes> {
        use crate::quantity::Count;
        let mk = |id: i64, icon: &str, held: Option<Count>| {
            Some(HeldCell {
                id,
                name: format!("box-{id}"),
                icon: icon.to_owned(),
                held,
                need: None,
            })
        };
        vec![
            SkillBoxes {
                all: true,
                schools: vec!["トリニティ".to_owned(), "ゲヘナ".to_owned()],
                bd: [
                    mk(
                        100,
                        "item_icon_exskillcd_selection_0",
                        Some(Count::Exact(10)),
                    ),
                    mk(
                        101,
                        "item_icon_exskillcd_selection_1",
                        Some(Count::Exact(20)),
                    ),
                    mk(
                        102,
                        "item_icon_exskillcd_selection_2",
                        Some(Count::Exact(5)),
                    ),
                    mk(
                        103,
                        "item_icon_exskillcd_selection_3",
                        Some(Count::Exact(3)),
                    ),
                ],
                notes: [
                    mk(
                        200,
                        "item_icon_skillbook_selection_0",
                        Some(Count::Exact(40)),
                    ),
                    mk(
                        201,
                        "item_icon_skillbook_selection_1",
                        Some(Count::Exact(12)),
                    ),
                    mk(
                        202,
                        "item_icon_skillbook_selection_2",
                        Some(Count::Exact(8)),
                    ),
                    mk(203, "item_icon_skillbook_selection_3", None),
                ],
            },
            SkillBoxes {
                all: false,
                schools: vec!["ゲヘナ".to_owned()],
                bd: [
                    mk(
                        110,
                        "item_icon_exskillcd_selection_0",
                        Some(Count::Exact(4)),
                    ),
                    mk(
                        111,
                        "item_icon_exskillcd_selection_1",
                        Some(Count::Exact(5)),
                    ),
                    mk(
                        112,
                        "item_icon_exskillcd_selection_2",
                        Some(Count::Exact(2)),
                    ),
                    mk(
                        113,
                        "item_icon_exskillcd_selection_3",
                        Some(Count::Exact(1)),
                    ),
                ],
                notes: [
                    mk(
                        210,
                        "item_icon_skillbook_selection_0",
                        Some(Count::Exact(6)),
                    ),
                    mk(
                        211,
                        "item_icon_skillbook_selection_1",
                        Some(Count::Exact(3)),
                    ),
                    mk(
                        212,
                        "item_icon_skillbook_selection_2",
                        Some(Count::Exact(1)),
                    ),
                    mk(213, "item_icon_skillbook_selection_3", None),
                ],
            },
        ]
    }

    #[test]
    fn for_schedule_rooms_groups_eight_school_cards_with_split_mid_tier_and_tier_icons() {
        let schools = vec![sample_schedule_school("ゲヘナ", "gehenna")];
        let seen = ScheduleRoomsSeen {
            location_index: 2,
            location: "ゲヘナ学園・中央区",
            school: Some("ゲヘナ"),
            slots: [true; 8],
        };
        let marks = for_schedule_rooms(&seen, &schools, &[]);
        assert_eq!(
            marks.len(),
            10,
            "5 rarity frames + 5 single-tier stock tables"
        );

        let frames: Vec<(Area, Role)> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::Frame {
                    area,
                    shape: Shape::Rounded,
                    role,
                    rank: None,
                    tag: None,
                    anchor: Anchor::Middle,
                } => Some((*area, *role)),
                _ => None,
            })
            .collect();
        assert_eq!(
            frames,
            vec![
                ((193.0, 271.0, 1216.0, 485.0), Role::TierN),
                ((1226.0, 271.0, 1732.0, 485.0), Role::TierR),
                ((193.0, 497.0, 699.0, 711.0), Role::TierR),
                ((710.0, 497.0, 1732.0, 711.0), Role::TierSr),
                ((193.0, 724.0, 1216.0, 938.0), Role::TierSsr),
            ]
        );

        let tables: Vec<(usize, Role, Option<&str>, Option<&str>)> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::StockTable {
                    tier_start,
                    role,
                    rows,
                    anchor: Anchor::Middle,
                    ..
                } => Some((
                    *tier_start,
                    *role,
                    rows.first().and_then(|r| r.icon.as_deref()),
                    rows.get(1).and_then(|r| r.icon.as_deref()),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            tables,
            vec![
                (
                    0,
                    Role::TierN,
                    Some("item_icon_material_exskill_gehenna_0"),
                    Some("item_icon_skillbook_gehenna_0"),
                ),
                (
                    1,
                    Role::TierR,
                    Some("item_icon_material_exskill_gehenna_1"),
                    Some("item_icon_skillbook_gehenna_1"),
                ),
                (
                    1,
                    Role::TierR,
                    Some("item_icon_material_exskill_gehenna_1"),
                    Some("item_icon_skillbook_gehenna_1"),
                ),
                (
                    2,
                    Role::TierSr,
                    Some("item_icon_material_exskill_gehenna_2"),
                    Some("item_icon_skillbook_gehenna_2"),
                ),
                (
                    3,
                    Role::TierSsr,
                    Some("item_icon_material_exskill_gehenna_3"),
                    Some("item_icon_skillbook_gehenna_3"),
                ),
            ]
        );
    }

    #[test]
    fn for_schedule_rooms_handles_seven_card_schale_choice_boxes_and_partial_unlocks() {
        let boxes = sample_skill_boxes();
        let schale = ScheduleRoomsSeen {
            location_index: 0,
            location: "シャーレオフィス",
            school: None,
            slots: [true, true, true, true, true, true, true, false],
        };
        let marks = for_schedule_rooms(&schale, &[], &boxes);
        assert_eq!(
            marks.len(),
            10,
            "7-card Schale emits 5 frames + 5 box tables"
        );

        // Top-tier (最上級) wraps Card 7 alone (right edge 699, not Card 8's 1216).
        let Some(Mark::Frame { area, role, .. }) = marks.get(8) else {
            panic!("expected 5th frame for 最上級");
        };
        assert_eq!(*role, Role::TierSsr);
        assert_eq!(*area, (193.0, 724.0, 699.0, 938.0));

        // Choice-box counts sum across sets (最上級 BD = 3 + 1 = 4, notes = unread —).
        let Some(Mark::StockTable {
            bottom_left,
            tier_start,
            rows,
            ..
        }) = marks.get(9)
        else {
            panic!("expected 5th stock table for 最上級");
        };
        assert_eq!(*tier_start, 3);
        assert_eq!(
            *bottom_left,
            (698.0 - 8.0 - SCHEDULE_ROOM_TABLE_WIDTH, 937.0 - 8.0)
        );
        assert_eq!(
            rows[0].icon.as_deref(),
            Some("item_icon_exskillcd_selection_3")
        );
        assert_eq!(
            rows[1].icon.as_deref(),
            Some("item_icon_skillbook_selection_3")
        );
        assert_eq!(
            rows[0].tiers,
            vec![StockCell::Single(StockValue {
                text: "4".to_owned(),
                role: Role::Neutral,
                unread: false,
            })]
        );
        assert_eq!(
            rows[1].tiers,
            vec![StockCell::Single(StockValue {
                text: "—".to_owned(),
                role: Role::Neutral,
                unread: true,
            })]
        );

        // Without box data, shared location still emits rarity borders only.
        let frames_only = for_schedule_rooms(&schale, &[], &[]);
        assert_eq!(frames_only.len(), 5);
        assert!(frames_only.iter().all(|m| matches!(m, Mark::Frame { .. })));

        // Partially unlocked (only Cards 1..3 present): emits 初級 (1-2) and 中級 #1 (3) only.
        let partial = ScheduleRoomsSeen {
            location_index: 2,
            location: "ゲヘナ学園・中央区",
            school: Some("ゲヘナ"),
            slots: [true, true, true, false, false, false, false, false],
        };
        let partial_marks = for_schedule_rooms(&partial, &[], &[]);
        assert_eq!(partial_marks.len(), 2, "only present groups emit frames");
    }

    #[test]
    fn for_schedule_chosen_places_four_tier_table_left_of_all_schedules_button() {
        let schools = vec![sample_schedule_school("ゲヘナ", "gehenna")];
        let boxes = sample_skill_boxes();
        let chosen = ScheduleChosenSeen {
            location_index: 2,
            location: "ゲヘナ学園・中央区",
            school: Some("ゲヘナ"),
        };

        let marks = for_schedule_chosen(&chosen, &schools, &boxes);
        assert_eq!(marks.len(), 1, "emits one StockTable beside the button");
        let Mark::StockTable {
            bottom_left,
            width,
            role,
            tier_start,
            rows,
            anchor,
        } = &marks[0]
        else {
            panic!("expected StockTable mark");
        };
        assert_eq!(*anchor, Anchor::Bottom);
        assert_eq!(*role, Role::Recommend);
        assert_eq!(*tier_start, 0, "all 4 tiers 初級..最上級");
        assert!(approx(*width, SCHEDULE_CHOSEN_TABLE_WIDTH));
        assert!(
            bottom_left.0 + width + 10.0 < schedule::ALL_SCHEDULES_BUTTON.0,
            "table right edge must stay cleanly left of the 「すべてのスケジュール」 button"
        );
        let top = bottom_left.1 - stock_table_ref_height(rows.len());
        assert!(
            top >= schedule::ALL_SCHEDULES_BUTTON.1
                && bottom_left.1 <= schedule::ALL_SCHEDULES_BUTTON.3,
            "table must sit vertically aligned with the 「すべてのスケジュール」 button"
        );
        assert_eq!(rows.len(), 2, "Row 1 = BD, Row 2 = tech notes");
        assert_eq!(
            rows[0].icon.as_deref(),
            Some("item_icon_material_exskill_gehenna_3")
        );
        assert_eq!(
            rows[1].icon.as_deref(),
            Some("item_icon_skillbook_gehenna_3")
        );
        assert_eq!(
            rows[0].tiers,
            vec![
                StockCell::Single(StockValue {
                    text: "999".to_owned(),
                    role: Role::Good,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "—".to_owned(),
                    role: Role::Neutral,
                    unread: true,
                }),
                StockCell::Single(StockValue {
                    text: "0".to_owned(),
                    role: Role::Urgent,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "14".to_owned(),
                    role: Role::Recommend,
                    unread: false,
                }),
            ]
        );
        assert_eq!(
            rows[1].tiers,
            vec![
                StockCell::Single(StockValue {
                    text: "888".to_owned(),
                    role: Role::Good,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "9,999".to_owned(),
                    role: Role::Good,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "12K".to_owned(),
                    role: Role::Good,
                    unread: false,
                }),
                StockCell::Single(StockValue {
                    text: "24".to_owned(),
                    role: Role::Urgent,
                    unread: false,
                }),
            ]
        );

        // End of school chosen test; shared choice-box coverage lives in its own test below.
    }

    #[test]
    fn for_schedule_chosen_handles_shared_choice_boxes_and_missing_data() {
        let schools = vec![sample_schedule_school("ゲヘナ", "gehenna")];
        let boxes = sample_skill_boxes();
        let chosen = ScheduleChosenSeen {
            location_index: 2,
            location: "ゲヘナ学園・中央区",
            school: Some("ゲヘナ"),
        };
        let schale = ScheduleChosenSeen {
            location_index: 0,
            location: "シャーレオフィス",
            school: None,
        };
        let shared_marks = for_schedule_chosen(&schale, &schools, &boxes);
        assert_eq!(shared_marks.len(), 1);
        let Mark::StockTable {
            rows: box_rows,
            tier_start: box_tier_start,
            anchor: box_anchor,
            ..
        } = &shared_marks[0]
        else {
            panic!("expected shared choice-box StockTable");
        };
        assert_eq!(*box_tier_start, 0);
        assert_eq!(*box_anchor, Anchor::Bottom);
        assert_eq!(
            box_rows[0].icon.as_deref(),
            Some("item_icon_exskillcd_selection_3")
        );
        assert_eq!(
            box_rows[1].icon.as_deref(),
            Some("item_icon_skillbook_selection_3")
        );
        assert_eq!(
            box_rows[0].tiers[3],
            StockCell::Single(StockValue {
                text: "4".to_owned(),
                role: Role::Neutral,
                unread: false,
            })
        );

        // Missing school or empty skill_boxes emits nothing cleanly.
        assert_eq!(for_schedule_chosen(&schale, &schools, &[]), Vec::new());
        assert_eq!(for_schedule_chosen(&chosen, &[], &boxes), Vec::new());
    }

    #[test]
    fn for_screen_dispatches_schedule_chosen_and_prefers_schedule_rooms_when_both_set() {
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        let mut snap = Snapshot::starting(&rec, &crate::keep::Kept::default(), None);
        snap.kinds.schools = vec![sample_schedule_school("アビドス", "abydos")];
        let chosen = ScheduleChosenSeen {
            location_index: 3,
            location: "アビドス高等学校",
            school: Some("アビドス"),
        };
        let rooms = ScheduleRoomsSeen {
            location_index: 3,
            location: "アビドス高等学校",
            school: Some("アビドス"),
            slots: [true; 8],
        };

        let chosen_marks = for_screen(
            &snap,
            Some(Place::Schedule(Some("アビドス"))),
            ScreenViews {
                schedule_chosen: Some(&chosen),
                ..ScreenViews::default()
            },
        );
        assert_eq!(chosen_marks.len(), 1);
        assert!(matches!(chosen_marks[0], Mark::StockTable { .. }));

        // If the All Schedules rooms modal is active, rooms overlay takes precedence.
        let both_marks = for_screen(
            &snap,
            Some(Place::Schedule(Some("アビドス"))),
            ScreenViews {
                schedule_chosen: Some(&chosen),
                schedule_rooms: Some(&rooms),
                ..ScreenViews::default()
            },
        );
        assert_eq!(both_marks.len(), 10);
    }

    fn sample_slot_row(name: &str, icon: &str, golden: u32, pieces: f64) -> SlotRow {
        use crate::work::{Golden, Stock};
        SlotRow {
            name: name.to_owned(),
            icon: icon.to_owned(),
            golden: Golden {
                students: golden,
                slots: 1,
                all: 9,
                total: 24,
            },
            top: Stock {
                held: (pieces * 60.0).round() as u64,
                about: false,
                need: 60,
                pieces,
            },
            universal: Stock {
                held: 0,
                about: false,
                need: 100,
                pieces: 0.0,
            },
        }
    }

    fn sample_nine_slots() -> Vec<SlotRow> {
        vec![
            sample_slot_row("帽子", "equipment_icon_hat_tier10", 5, 0.5),
            sample_slot_row("グローブ", "equipment_icon_gloves_tier10", 4, 2.3),
            sample_slot_row("シューズ", "equipment_icon_shoes_tier10", 4, 8.0),
            sample_slot_row("バッグ", "equipment_icon_bag_tier10", 4, 0.0),
            sample_slot_row("バッジ", "equipment_icon_badge_tier10", 2, 1.9),
            sample_slot_row("ヘアピン", "equipment_icon_hairpin_tier10", 5, 12.4),
            sample_slot_row("お守り", "equipment_icon_charm_tier10", 3, 3.0),
            sample_slot_row("腕時計", "equipment_icon_watch_tier10", 6, 4.1),
            sample_slot_row("ネックレス", "equipment_icon_necklace_tier10", 3, 15.2),
        ]
    }

    fn sample_hard_card(
        id: i64,
        name: &str,
        star: Option<u8>,
        held: Option<u32>,
        reserved: bool,
    ) -> HardCard {
        use crate::quantity::Count;
        HardCard {
            id,
            name: name.to_owned(),
            icon: format!("item_icon_secretstone_{id}"),
            stages: vec!["18-3".to_owned()],
            ap: 60,
            star,
            held: held.map(Count::Exact),
            done: star == Some(crate::plan::TOP_STAR),
            reserved,
        }
    }

    #[test]
    fn mission_equipment_grid_renders_single_narrow_column_for_nine_slots_and_wraps_for_t11() {
        assert_eq!(mission_equipment_grid(&[], true), None);

        let nine = sample_nine_slots();
        // Unread equipment must render muted "—" (Neutral, unread=true) instead of urgent red "0.0".
        let Mark::CountGrid {
            columns: unread_cols,
            ..
        } = mission_equipment_grid(&nine, false).expect("unread slots still render CountGrid")
        else {
            panic!("expected CountGrid");
        };
        for entry in unread_cols[0].entries.iter().flatten() {
            assert_eq!(entry.value.text, "—");
            assert_eq!(entry.value.role, Role::Neutral);
            assert!(entry.value.unread);
        }

        let mark = mission_equipment_grid(&nine, true).expect("9 T10 slots emit a CountGrid");
        let Mark::CountGrid {
            bottom_right,
            role,
            group_size,
            columns,
            anchor,
        } = mark
        else {
            panic!("expected CountGrid");
        };
        assert_eq!(bottom_right, MISSION_EQUIP_BOTTOM_RIGHT);
        assert_eq!(role, Role::Recommend);
        assert_eq!(group_size, 3);
        assert_eq!(anchor, Anchor::Middle);
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].header.as_deref(), Some("T10 個分"));
        assert_eq!(columns[0].entries.len(), 9);

        let hat = columns[0].entries[0].as_ref().expect("hat entry");
        assert_eq!(hat.icon.as_deref(), Some("equipment_icon_hat_tier10"));
        assert_eq!(hat.value.text, "0.5");
        assert_eq!(hat.value.role, Role::Urgent, "< 1.0 piece is Urgent red");

        let gloves = columns[0].entries[1].as_ref().expect("gloves entry");
        assert_eq!(gloves.value.text, "2.3");
        assert_eq!(gloves.value.role, Role::Warn, "< golden is Warn gold");

        let shoes = columns[0].entries[2].as_ref().expect("shoes entry");
        assert_eq!(shoes.value.text, "8.0");
        assert_eq!(shoes.value.role, Role::Good, ">= golden is Good green");

        let (w1, h1) = count_grid_ref_size(&columns, group_size);
        assert!(w1 <= 104.0, "single column stays ultra-narrow: {w1}");
        assert!(
            bottom_right.0 < 1001.6,
            "right edge stays strictly left of stage list"
        );
        assert!(
            bottom_right.1 < 826.3,
            "bottom edge stays strictly above bottom white bar / 一括掃討"
        );
        assert!(
            bottom_right.1 - h1 > 496.0,
            "top edge stays strictly below campaign banner"
        );

        // Future Area 31: 9 T10 + 6 T11 = 15 items wraps into 2 ultra-narrow columns without
        // growing taller or colliding with the full 21-student Hard grid on the left, deriving
        // each column's tier header from its icon tier.
        let mut fifteen = nine;
        fifteen.extend(sample_nine_slots().into_iter().take(6).map(|mut s| {
            s.icon = s.icon.replace("_tier10", "_tier11");
            s
        }));
        let Mark::CountGrid {
            columns: cols2,
            group_size: gs2,
            ..
        } = mission_equipment_grid(&fifteen, true).expect("15 slots emit a 2-col CountGrid")
        else {
            panic!("expected CountGrid");
        };
        assert_eq!(cols2.len(), 2);
        assert_eq!(cols2[0].header.as_deref(), Some("T10 個分"));
        assert_eq!(cols2[1].header.as_deref(), Some("T11 個分"));
        assert_eq!(cols2[1].entries.len(), 6);
        let (w2, h2) = count_grid_ref_size(&cols2, gs2);
        assert!((h2 - h1).abs() < 0.01, "wrapping keeps height unchanged");
        let (max_hard_w, _) =
            student_grid_ref_size(MISSION_HARD_MAX_COLS, MISSION_HARD_MAX_VISIBLE, true);
        assert!(
            MISSION_EQUIP_BOTTOM_RIGHT.0 - w2
                > MISSION_HARD_GRID_LEFT_CLEAR_ARROW + max_hard_w + 10.0,
            "2-column T10+T11 grid stays strictly clear of full 21-student Hard grid even when arrow-shifted"
        );

        // In-place T11 upgrade (all 9 slots upgraded to _tier11) derives "T11 個分" on column 0.
        let t11_only: Vec<SlotRow> = sample_nine_slots()
            .into_iter()
            .map(|mut s| {
                s.icon = s.icon.replace("_tier10", "_tier11");
                s
            })
            .collect();
        let Mark::CountGrid {
            columns: t11_cols, ..
        } = mission_equipment_grid(&t11_only, true).expect("T11-only slots emit CountGrid")
        else {
            panic!("expected CountGrid");
        };
        assert_eq!(t11_cols[0].header.as_deref(), Some("T11 個分"));
    }

    #[test]
    fn mission_hard_grid_formats_star_badges_and_counts() {
        let none_reserved = vec![sample_hard_card(
            1,
            "アルの神名文字",
            Some(6),
            Some(80),
            false,
        )];
        assert_eq!(mission_hard_grid(&none_reserved, false), None);

        let cards = vec![
            sample_hard_card(1, "アルの神名文字", Some(6), Some(148), true),
            sample_hard_card(2, "ヒナの神名文字", Some(3), Some(85), true),
            sample_hard_card(3, "ホシノの神名文字", None, None, true),
            sample_hard_card(4, "イオリの神名文字", Some(8), Some(12), true),
            sample_hard_card(5, "シロコの神名文字", Some(5), Some(30), false),
        ];
        let mark =
            mission_hard_grid(&cards, false).expect("reserved Hard students emit StudentGrid");
        assert_eq!(mark.kind_name(), "student_grid");
        let Mark::StudentGrid {
            bottom_left,
            title,
            overflow,
            role,
            columns,
            tiles,
            anchor,
        } = mark
        else {
            panic!("expected StudentGrid");
        };
        assert_eq!(title, MISSION_HARD_GRID_TITLE);
        assert_eq!(overflow, None);
        assert_eq!(role, Role::Recommend);
        assert_eq!(anchor, Anchor::Middle);
        assert_eq!(
            bottom_left,
            (MISSION_HARD_GRID_LEFT, MISSION_HARD_GRID_BOTTOM)
        );
        assert_eq!(columns, 4, "4 students render in 1 row of 4 columns");
        assert_eq!(tiles.len(), 4, "unreserved students excluded");

        assert_eq!(tiles[0].icon.as_deref(), Some("item_icon_secretstone_1"));
        assert_eq!(tiles[0].fallback_label, "アル");
        assert_eq!(tiles[0].star, StarBadge::Weapon(2));
        assert_eq!(tiles[0].count, "148");
        assert!(!tiles[0].count_unread);
        assert!(!tiles[0].done);

        assert_eq!(tiles[1].star, StarBadge::Student(3));
        assert_eq!(tiles[1].count, "85");
        assert!(!tiles[1].done);

        assert_eq!(tiles[2].star, StarBadge::Unknown);
        assert_eq!(tiles[2].count, "?");
        assert!(tiles[2].count_unread);

        assert_eq!(tiles[3].star, StarBadge::Weapon(4));
        assert_eq!(tiles[3].count, "12");
        assert!(tiles[3].done);

        assert_eq!(StarBadge::from_star(Some(0)), StarBadge::Unknown);
        assert_eq!(
            student_grid_ref_size(1, 1, true).0,
            STUDENT_GRID_MIN_TITLE_W,
            "1-column titled grid keeps minimum width floor so header never clips"
        );
        // 1-row grid (y = 699..818) stays well below < arrow plate (y <= 609.5) and never shifts.
        let Mark::StudentGrid {
            bottom_left: bl_one_row,
            ..
        } = mission_hard_grid(&cards, true).expect("1-row grid with arrow")
        else {
            panic!("expected StudentGrid");
        };
        assert_eq!(bl_one_row.0, MISSION_HARD_GRID_LEFT);
    }

    #[test]
    fn mission_hard_grid_shows_up_to_21_and_overflow_beyond_21() {
        let make_n = |n: usize| -> Vec<HardCard> {
            (0..n)
                .map(|i| {
                    sample_hard_card(
                        100 + i as i64,
                        &format!("生徒{i}の神名文字"),
                        Some(5),
                        Some(10 + i as u32),
                        true,
                    )
                })
                .collect()
        };

        let Mark::StudentGrid {
            columns: cols_15,
            tiles: tiles_15,
            overflow: ov_15,
            ..
        } = mission_hard_grid(&make_n(15), false).expect("15 reserved")
        else {
            panic!("expected StudentGrid");
        };
        assert_eq!(tiles_15.len(), 15);
        assert_eq!(cols_15, 5, "15 students balance into 5 cols x 3 rows");
        assert_eq!(ov_15, None, "15 <= 21 must not truncate");

        let Mark::StudentGrid {
            bottom_left: bl_21,
            columns: cols_21,
            tiles: tiles_21,
            overflow: ov_21,
            ..
        } = mission_hard_grid(&make_n(21), false).expect("21 reserved")
        else {
            panic!("expected StudentGrid");
        };
        assert_eq!(tiles_21.len(), 21, "all 21 students must be shown");
        assert_eq!(cols_21, 7, "21 students fill 7 cols x 3 rows");
        assert_eq!(ov_21, None, "21 is within the mandatory cap");
        let (w_21, h_21) = student_grid_ref_size(cols_21, tiles_21.len(), true);
        assert!(
            bl_21.1 - h_21 > 496.0,
            "3-row 21-student grid stays strictly below campaign banner: top={}",
            bl_21.1 - h_21
        );
        assert!(
            bl_21.1 < 826.3,
            "bottom stays strictly above ☆ スター獲得状況 / 獲得済み / 一括掃討"
        );
        assert!(
            bl_21.0 + w_21 < 806.0,
            "21-student grid stays strictly left of Area 31 2-col equipment grid: right={}",
            bl_21.0 + w_21
        );

        // More than 21 reserved (e.g. 24) keeps all 21 tiles visible and shows "ほか 3 名" in header.
        let Mark::StudentGrid {
            bottom_left: bl_24,
            columns: cols_24,
            tiles: tiles_24,
            overflow: ov_24,
            ..
        } = mission_hard_grid(&make_n(24), true).expect("24 reserved with long arrow")
        else {
            panic!("expected StudentGrid");
        };
        assert_eq!(tiles_24.len(), 21, "all 21 mandatory slots stay displayed");
        assert_eq!(cols_24, 7);
        assert_eq!(ov_24.as_deref(), Some("ほか 3 名"));
        assert_eq!(
            bl_24.0, MISSION_HARD_GRID_LEFT_CLEAR_ARROW,
            "multi-row grid shifts right to stay clear of wide unmet < arrow plate"
        );
        assert!(
            bl_24.0 + w_21 < 806.0,
            "even when arrow-shifted, 21-student grid clears Area 31 2-col equipment grid: right={}",
            bl_24.0 + w_21
        );
    }

    #[test]
    fn for_mission_emits_equipment_and_hard_grids_on_both_normal_and_hard_tabs() {
        let slots = sample_nine_slots();
        let hard = vec![sample_hard_card(
            1,
            "アルの神名文字",
            Some(6),
            Some(148),
            true,
        )];
        let visible = sample_mission_stages(29, &[2, 3, 4, 5]);
        let normal_seen = MissionSeen {
            area: 29,
            tab: MissionTab::Normal,
            stages: visible.clone(),
        };
        let hard_seen = MissionSeen {
            area: 29,
            tab: MissionTab::Hard,
            stages: visible,
        };
        let farm = sample_unmet_farm(&["28-1", "29-3"]);

        let normal_marks = for_mission(&normal_seen, Some(&farm), &slots, true, &hard);
        assert!(normal_marks.iter().any(|m| matches!(m, Mark::Frame { .. })));
        assert!(normal_marks.iter().any(|m| matches!(m, Mark::Arrow { .. })));
        assert!(
            normal_marks
                .iter()
                .any(|m| matches!(m, Mark::CountGrid { .. }))
        );
        assert!(
            normal_marks
                .iter()
                .any(|m| matches!(m, Mark::StudentGrid { .. }))
        );

        let hard_marks = for_mission(&hard_seen, Some(&farm), &slots, true, &hard);
        assert!(
            !hard_marks.iter().any(|m| matches!(
                m,
                Mark::Frame { .. } | Mark::Arrow { .. } | Mark::Seek { .. }
            )),
            "Hard tab never emits Normal stage frames, seeks, or arrows"
        );
        assert_eq!(
            hard_marks.len(),
            2,
            "Hard tab emits CountGrid + StudentGrid"
        );
        assert!(matches!(hard_marks[0], Mark::CountGrid { .. }));
        assert!(matches!(hard_marks[1], Mark::StudentGrid { .. }));
    }

    #[test]
    fn for_mission_shifts_multi_row_hard_grid_only_when_left_arrow_plate_reaches_card() {
        let slots = sample_nine_slots();
        let hard_15: Vec<HardCard> = (0..15)
            .map(|i| {
                sample_hard_card(
                    200 + i,
                    &format!("生徒{i}の神名文字"),
                    Some(6),
                    Some(20),
                    true,
                )
            })
            .collect();
        let seen = MissionSeen {
            area: 29,
            tab: MissionTab::Normal,
            stages: sample_mission_stages(29, &[1, 2, 3, 4]),
        };
        let grid_left = |farm: &Farm| -> f32 {
            for_mission(&seen, Some(farm), &slots, true, &hard_15)
                .into_iter()
                .find_map(|m| match m {
                    Mark::StudentGrid { bottom_left, .. } => Some(bottom_left.0),
                    _ => None,
                })
                .expect("StudentGrid emitted")
        };

        // Single earlier Top-3 stage ("#2 28-3") stays left of x = 132 -> grid stays at 148.0.
        let reached_single = sample_reached_farm(&["29-2", "28-3", "29-1"]);
        assert_eq!(grid_left(&reached_single), MISSION_HARD_GRID_LEFT);

        // Two earlier Top-3 stages ("#2 28-3 など") extend past x = 148 -> grid shifts to 204.0.
        let reached_multi = sample_reached_farm(&["29-2", "28-3", "27-1"]);
        assert_eq!(
            grid_left(&reached_multi),
            MISSION_HARD_GRID_LEFT_CLEAR_ARROW
        );

        // Unmet earlier area ("Area 24 (24-1 など)") extends to x ≈ 198 -> grid shifts to 204.0.
        let unmet_multi = sample_unmet_farm(&["24-1", "24-2"]);
        assert_eq!(grid_left(&unmet_multi), MISSION_HARD_GRID_LEFT_CLEAR_ARROW);
    }

    #[test]
    fn for_list_progress_places_slanted_plate_above_hoyusu_with_bottom_anchor() {
        use crate::{List, watch::ListProgress};

        let items_initial = ListProgress {
            list: List::Items,
            read: 0,
            updated: 0,
        };
        let marks = for_list_progress(&items_initial);
        assert_eq!(marks.len(), 1);
        let Mark::Plate {
            at,
            height,
            align,
            role,
            icon,
            text,
            anchor,
        } = &marks[0]
        else {
            panic!("expected Mark::Plate");
        };
        assert_eq!(*align, Align::Right);
        assert_eq!(*anchor, Anchor::Bottom);
        assert_eq!(*role, Role::Neutral);
        assert_eq!(*icon, None);
        assert_eq!(text, "読取 0 / 更新 0");
        assert!(
            at.0 <= 886.5 && at.0 >= 860.0,
            "Items plate aligns with right edge above 保有数: x={}",
            at.0
        );
        assert!(
            at.1 + height * 0.5 < 706.8,
            "Items plate bottom stays strictly above dark-navy detail banner top (706.8)"
        );

        let items_reading = ListProgress {
            list: List::Items,
            read: 20,
            updated: 0,
        };
        let Mark::Plate { role, text, .. } = &for_list_progress(&items_reading)[0] else {
            panic!("expected Mark::Plate");
        };
        assert_eq!(*role, Role::Recommend);
        assert_eq!(text, "読取 20 / 更新 0");

        let equip_updated = ListProgress {
            list: List::Equipment,
            read: 1_024,
            updated: 12,
        };
        let equip_marks = for_list_progress(&equip_updated);
        let Mark::Plate {
            at: eq_at,
            height: eq_h,
            align: eq_align,
            role: eq_role,
            text: eq_text,
            anchor: eq_anchor,
            ..
        } = &equip_marks[0]
        else {
            panic!("expected Mark::Plate");
        };
        assert_eq!(*eq_align, Align::Right);
        assert_eq!(*eq_anchor, Anchor::Bottom);
        assert_eq!(*eq_role, Role::Good);
        assert_eq!(eq_text, "読取 1,024 / 更新 12");
        assert!(
            eq_at.0 <= 955.0 && eq_at.0 >= 930.0 && eq_at.0 < 999.0,
            "Equipment plate aligns above 保有数 and stays clear of リスト panel: x={}",
            eq_at.0
        );
        assert!(
            eq_at.1 + eq_h * 0.5 < 827.7,
            "Equipment plate bottom stays strictly above dark-navy detail banner top (827.7)"
        );

        // for_screen gives list_progress precedence even while stale Place::Shop lingers for <3 frames.
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        let snap = Snapshot::starting(&rec, &crate::keep::Kept::default(), None);
        let routed = for_screen(
            &snap,
            Some(Place::Screen(NORMAL_SHOP_SCREEN)),
            ScreenViews {
                list_progress: Some(&equip_updated),
                ..ScreenViews::default()
            },
        );
        assert_eq!(routed, equip_marks);
    }

    fn sample_kakera_inputs() -> (Vec<StudentRow>, Vec<Row>, Vec<VisibleCard>) {
        use crate::{
            quantity::Count,
            student::{Training, Weapon},
        };

        let student = |id: i64, rarity: Option<u8>, weapon: Option<Option<Weapon>>| StudentRow {
            id,
            name: format!("生徒{id}"),
            training: Training {
                level: Some(90),
                rarity,
                bond: Some(20),
                skills: [Some(5), Some(10), Some(10), Some(10)],
                weapon,
                equipment: [None, None, None],
                gear: Some(0),
                ability: [Some(0), Some(0), Some(0)],
            },
        };
        let eleph = |id: i64, count: Count| Row {
            id,
            name: format!("生徒{id}の神名文字"),
            icon: format!("item_icon_secretstone_{id}"),
            tier: None,
            count,
            rarity: None,
            eleph: true,
        };
        let card = |id: i64, x0: f32, y0: f32| VisibleCard {
            id,
            coin: "神名のカケラ".to_owned(),
            left: 400,
            eleph: true,
            icon_area: (x0, y0, x0 + 210.0, y0 + 132.0),
            buy_area: (x0 + 8.0, y0 + 160.0, x0 + 202.0, y0 + 250.0),
        };
        let students = vec![
            student(1, Some(3), Some(None)),
            student(
                2,
                Some(5),
                Some(Some(Weapon {
                    level: 40,
                    stars: 2,
                })),
            ),
            student(
                3,
                Some(5),
                Some(Some(Weapon {
                    level: 60,
                    stars: 4,
                })),
            ),
            student(4, Some(5), None),
        ];
        let items = vec![
            eleph(1, Count::Exact(0)),
            eleph(2, Count::Exact(1_234)),
            eleph(3, Count::Thousands(10)),
        ];
        let visible = vec![
            card(1, 940.0, 290.0),
            card(2, 1165.0, 290.0),
            card(3, 1390.0, 290.0),
            card(4, 1615.0, 290.0),
            card(5, 940.0, 620.0),
        ];
        (students, items, visible)
    }

    #[test]
    fn for_kakera_shop_formats_star_badges_counts_and_boundary_states() {
        let (students, items, visible) = sample_kakera_inputs();
        assert_eq!(
            for_kakera_shop(&students, &items, &[]),
            Vec::new(),
            "empty visible cards emit no marks"
        );

        let marks = for_kakera_shop(&students, &items, &visible);
        assert_eq!(marks.len(), 5);
        assert_eq!(marks[0].kind_name(), "eleph_badge");

        let summary: Vec<_> = marks
            .iter()
            .map(|m| match m {
                Mark::ElephBadge {
                    at,
                    max_width,
                    star,
                    count,
                    count_unread,
                    done,
                    anchor,
                } => (
                    *at,
                    *max_width,
                    *star,
                    count.as_str(),
                    *count_unread,
                    *done,
                    *anchor,
                ),
                other => panic!("expected Mark::ElephBadge, got {other:?}"),
            })
            .collect();

        assert_eq!(
            summary,
            vec![
                (
                    (1045.0, 286.0),
                    202.0,
                    StarBadge::Student(3),
                    "0",
                    false,
                    false,
                    Anchor::Top,
                ),
                (
                    (1270.0, 286.0),
                    202.0,
                    StarBadge::Weapon(2),
                    "1,234",
                    false,
                    false,
                    Anchor::Top,
                ),
                (
                    (1495.0, 286.0),
                    202.0,
                    StarBadge::Weapon(4),
                    "10K",
                    false,
                    true,
                    Anchor::Top,
                ),
                (
                    (1720.0, 286.0),
                    202.0,
                    StarBadge::Unknown,
                    "?",
                    true,
                    false,
                    Anchor::Top,
                ),
                (
                    (1045.0, 616.0),
                    202.0,
                    StarBadge::Unknown,
                    "?",
                    true,
                    false,
                    Anchor::Top,
                ),
            ],
            "yellow/cyan/grey star badges, confirmed 0 vs unread '?', 10K, and 固有4 done flag"
        );
    }

    #[test]
    fn for_shop_emits_eleph_badges_across_all_six_shops_and_skips_non_eleph_cards() {
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        let snap = Snapshot::starting(&rec, &crate::keep::Kept::default(), None);
        let eleph_card = VisibleCard {
            id: 10000,
            coin: "総力戦コイン".to_owned(),
            left: 20,
            eleph: true,
            icon_area: (940.0, 290.0, 1150.0, 422.0),
            buy_area: (948.0, 450.0, 1142.0, 540.0),
        };
        let bd_card = VisibleCard {
            id: 3000,
            coin: "総力戦コイン".to_owned(),
            left: 40,
            eleph: false,
            icon_area: (1165.0, 290.0, 1375.0, 422.0),
            buy_area: (1173.0, 450.0, 1367.0, 540.0),
        };
        let mixed = vec![eleph_card.clone(), bd_card.clone()];

        // Kakera still emits badges for elephs only and requires matching ShopView.
        let kakera_view = ShopView {
            shop: "カケラ(文字)",
            cards: mixed.clone(),
        };
        assert!(
            for_shop(&snap, Place::Shop("カケラ(文字)"), None).is_empty(),
            "カケラ(文字) without ShopView emits nothing"
        );
        let kakera_marks = for_shop(&snap, Place::Shop("カケラ(文字)"), Some(&kakera_view));
        assert_eq!(kakera_marks.len(), 1);
        assert!(matches!(kakera_marks[0], Mark::ElephBadge { .. }));
        assert!(
            for_shop(&snap, Place::Shop("総力戦"), Some(&kakera_view)).is_empty(),
            "mismatched shop_view emits nothing on month-end shops"
        );

        // All 5 month-end shops emit ElephBadge only for `eleph: true` cards even with zero reservations.
        for shop in strategy::SHOPS {
            let view = ShopView {
                shop,
                cards: mixed.clone(),
            };
            let marks = for_shop(&snap, Place::Shop(shop), Some(&view));
            assert_eq!(
                marks.len(),
                1,
                "{shop}: exactly 1 ElephBadge for 1 eleph + 1 non-eleph card"
            );
            assert!(matches!(marks[0], Mark::ElephBadge { .. }));

            let non_eleph_only = ShopView {
                shop,
                cards: vec![bd_card.clone()],
            };
            assert!(
                for_shop(&snap, Place::Shop(shop), Some(&non_eleph_only)).is_empty(),
                "{shop}: non-eleph cards alone emit no ElephBadge"
            );
        }

        // 戦術対抗戦 (`Place::Screen(shop::ARENA_SCREEN)`) emits ElephBadge only for `eleph: true` cards.
        let arena_view = ShopView {
            shop: shop::ARENA_SCREEN,
            cards: mixed,
        };
        assert!(
            for_shop(&snap, Place::Screen(shop::ARENA_SCREEN), None).is_empty(),
            "戦術対抗戦 without ShopView emits nothing"
        );
        assert!(
            for_shop(&snap, Place::Screen(shop::ARENA_SCREEN), Some(&kakera_view)).is_empty(),
            "戦術対抗戦 with mismatched ShopView emits nothing"
        );
        let arena_marks = for_shop(&snap, Place::Screen(shop::ARENA_SCREEN), Some(&arena_view));
        assert_eq!(arena_marks.len(), 1);
        assert!(matches!(arena_marks[0], Mark::ElephBadge { .. }));
    }

    #[test]
    fn for_shop_coexists_month_end_reservations_and_eleph_badges() {
        let rec = crate::Recognizer::embedded().expect("embedded recognizer loads");
        let mut snap = Snapshot::starting(&rec, &crate::keep::Kept::default(), None);
        let (mut plan_shop, mut reserved, mut visible) = sample_month_end_inputs();
        // Flag card 101 (reserved, left=6) and card 303 (reserved, left=0) as student elephs;
        // card 404 (unreserved, left=40) stays non-eleph.
        visible[0].eleph = true;
        visible[1].eleph = true;
        visible[2].eleph = true;
        visible[3].eleph = false;
        plan_shop.cards[0].eleph = true;
        reserved.insert(Reserve {
            shop: "総力戦".to_owned(),
            id: 101,
            coin: "総力戦コイン".to_owned(),
        });
        snap.month_end = vec![plan_shop];
        snap.reserved = reserved;
        let view = ShopView {
            shop: "総力戦",
            cards: visible,
        };
        let marks = for_shop(&snap, Place::Shop("総力戦"), Some(&view));
        let lists = marks
            .iter()
            .filter(|m| matches!(m, Mark::List { .. }))
            .count();
        let frames = marks
            .iter()
            .filter(|m| matches!(m, Mark::Frame { .. }))
            .count();
        let badges = marks
            .iter()
            .filter(|m| matches!(m, Mark::ElephBadge { .. }))
            .count();
        assert_eq!(
            (lists, frames, badges),
            (1, 2, 3),
            "month-end shop emits 1 reservation list, 2 purchasable buy frames, and 3 eleph badges (including sold-out eleph, skipping non-eleph)"
        );
    }
}
