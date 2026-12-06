//! Pure guidance mark data structures and coordinate projection for Aoi's Windows game
//! window overlay.
//!
//! Screen-specific guide generators (shops, scrimmage, normal missions, commissions) emit
//! `Mark` values in a 1920x1080 reference coordinate space. `overlay` scales and renders
//! them onto any 16:9 or 4:3 client area using `Viewport` and `screen::Anchor`.

use crate::screen::{self, Anchor};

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
    /// Primary label (e.g. item or student name).
    pub label: String,
    /// Optional right-aligned detail (e.g. "x5" or "残り3回").
    pub detail: Option<String>,
    /// Accent role for this row's left bar and detail text.
    pub role: Role,
}

impl ListItem {
    /// Creates a row with `label` and `role`, without an icon or detail.
    pub fn new(label: impl Into<String>, role: Role) -> Self {
        Self {
            icon: None,
            label: label.into(),
            detail: None,
            role,
        }
    }

    /// Attaches a built-in icon name resolved via `crate::icon`.
    #[must_use]
    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// Attaches a right-aligned detail string (e.g. count or remaining stock).
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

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

    /// Sets the vertical aspect-ratio anchor (`Top`, `Middle`, or `Bottom`) on this mark.
    #[must_use]
    pub fn with_anchor(mut self, target: Anchor) -> Self {
        match &mut self {
            Self::Frame { anchor, .. }
            | Self::Plate { anchor, .. }
            | Self::List { anchor, .. }
            | Self::Arrow { anchor, .. } => *anchor = target,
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
    }
}
