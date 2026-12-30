//! GPU-resident `DirectComposition` transparent game overlay for Windows (`BlueArchive.exe`).
//!
//! Renders Tactical HUD `guide::Mark` primitives directly on the GPU via Direct3D 11, DXGI
//! composition swapchain (`DXGI_ALPHA_MODE_PREMULTIPLIED`, `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`),
//! `DirectComposition` (`WS_EX_NOREDIRECTIONBITMAP` with `WS_EX_LAYERED | WS_EX_TRANSPARENT`
//! cross-process click-through and zero GDI redirection surface), Direct2D, and DirectWrite.
//!
//! The exact same Direct2D + DirectWrite renderer also powers on-demand offscreen rendering for
//! MCP `capture_screenshot(target = "overlay")` and unit tests so live overlays and captured
//! overlay screenshots are pixel-identical.

use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use image::RgbImage;
use serde_json::json;

#[cfg(any(windows, test))]
use crate::guide::{
    Align, COUNT_GRID_COL_GAP, COUNT_GRID_COL_W, COUNT_GRID_GROUP_GAP, COUNT_GRID_HEADER_GAP,
    COUNT_GRID_HEADER_H, COUNT_GRID_LEFT_CHROME, COUNT_GRID_PAD_RIGHT, COUNT_GRID_PAD_Y,
    COUNT_GRID_ROW_GAP, COUNT_GRID_ROW_H, Direction, ELEPH_BADGE_HEIGHT, STOCK_TABLE_PAD_Y,
    STOCK_TABLE_ROW_GAP, STOCK_TABLE_ROW_H, STUDENT_GRID_COL_GAP, STUDENT_GRID_HEADER_GAP,
    STUDENT_GRID_HEADER_H, STUDENT_GRID_LEFT_CHROME, STUDENT_GRID_MIN_TITLE_W,
    STUDENT_GRID_PAD_RIGHT, STUDENT_GRID_PAD_Y, STUDENT_GRID_ROW_GAP, STUDENT_GRID_TILE_H,
    STUDENT_GRID_TILE_W,
};
use crate::{
    guide::{Mark, Viewport},
    live::{CaptureSource, LiveObservation, LiveState, OverlayComposition, OverlayCompositor},
};

/// Active polling cadence (<= 30 fps) while tracking the live Windows game window.
pub const ACTIVE_POLL: Duration = Duration::from_millis(33);

/// Relaxed polling cadence while idle (paused, disabled, no marks, non-Windows source, or no game window).
pub const IDLE_POLL: Duration = Duration::from_millis(200);

/// Continuous hidden duration after which temporary hides release GPU buffers and icon caches.
pub const IDLE_RELEASE_AFTER: Duration = Duration::from_secs(5);

/// Physical-pixel screen placement of the transparent overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Runtime OS platform used by the overlay visibility state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    Windows,
    Other,
}

/// Live presence and focus state of the captured PC game window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPresence {
    /// No PC game window is currently attached.
    Absent,
    /// Game window is minimized (`IsIconic`).
    Minimized,
    /// Game window exists and is not minimized, but another window is in the foreground.
    Background,
    /// Game window is in the foreground at the given physical-pixel client rectangle.
    Foreground(OverlayPlacement),
}

/// Snapshot of runtime inputs that decide whether the transparent overlay should be visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibilityInput {
    pub platform: TargetPlatform,
    pub enabled: bool,
    pub paused: bool,
    pub source: Option<CaptureSource>,
    pub window: WindowPresence,
    pub mark_count: usize,
}

/// Computes the overlay placement when all visibility invariants hold, or `None` when the
/// overlay must stay hidden.
pub fn evaluate_visibility(input: &VisibilityInput) -> Option<OverlayPlacement> {
    if input.platform != TargetPlatform::Windows
        || !input.enabled
        || input.paused
        || input.source != Some(CaptureSource::Window)
        || input.mark_count == 0
    {
        return None;
    }
    let WindowPresence::Foreground(rect) = input.window else {
        return None;
    };
    Viewport::new(rect.width, rect.height)?;
    Some(rect)
}

/// Returns whether the current state warrants immediately releasing GPU buffers and caches
/// rather than keeping them warm across short hides.
pub fn should_release_immediately(input: &VisibilityInput) -> bool {
    input.platform != TargetPlatform::Windows
        || !input.enabled
        || input.paused
        || input.source != Some(CaptureSource::Window)
        || matches!(input.window, WindowPresence::Absent)
}

/// Action emitted by `BufferLifecycle` on each overlay host tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferAction {
    /// Show/position the overlay at `placement` and render when dirty or resized.
    Show(OverlayPlacement),
    /// Hide the overlay window immediately without destroying GPU resources or caches.
    HideOnly,
    /// Hide the overlay window and release all GPU swapchain, D2D, `DComp`, and icon buffers.
    HideAndRelease,
}

/// Separates cheap `hide()` transitions from GPU `release_buffers()` teardown so rapid
/// scrolling or brief Alt-Tab transitions never thrash swapchain or icon allocations, while
/// sustained inactivity or pause/disable/exit drops idle GPU memory to zero.
#[derive(Debug, Clone)]
pub struct BufferLifecycle {
    idle_release_after: Duration,
    hidden_since: Option<Instant>,
    buffers_released: bool,
}

impl Default for BufferLifecycle {
    fn default() -> Self {
        Self::new(IDLE_RELEASE_AFTER)
    }
}

impl BufferLifecycle {
    /// Creates a lifecycle state machine with the given idle release threshold.
    pub fn new(idle_release_after: Duration) -> Self {
        Self {
            idle_release_after,
            hidden_since: None,
            buffers_released: true,
        }
    }

    /// Evaluates the next lifecycle action for `input` at timestamp `now`.
    pub fn step(&mut self, input: &VisibilityInput, now: Instant) -> BufferAction {
        if let Some(placement) = evaluate_visibility(input) {
            self.hidden_since = None;
            self.buffers_released = false;
            return BufferAction::Show(placement);
        }

        if should_release_immediately(input) {
            self.hidden_since = None;
            self.buffers_released = true;
            return BufferAction::HideAndRelease;
        }

        if self.buffers_released {
            return BufferAction::HideAndRelease;
        }

        let since = *self.hidden_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= self.idle_release_after {
            self.buffers_released = true;
            self.hidden_since = None;
            BufferAction::HideAndRelease
        } else {
            BufferAction::HideOnly
        }
    }

    /// Marks GPU buffers as released (e.g. after device-lost recovery).
    pub fn mark_released(&mut self) {
        self.buffers_released = true;
        self.hidden_since = None;
    }

    /// Whether GPU buffers are currently expected to be released.
    pub fn is_released(&self) -> bool {
        self.buffers_released
    }
}

/// Selects the overlay host loop wait interval for the current lifecycle action and inputs.
///
/// Uses `ACTIVE_POLL` (<= 30 fps) while tracking an active overlay or waiting for a hidden
/// overlay with live marks to return to the foreground, and drops to `IDLE_POLL` when no marks
/// are active (since `OverlayState::set_marks` wakes the host thread immediately via condvar).
pub fn host_poll_delay(action: BufferAction, input: &VisibilityInput) -> Duration {
    match action {
        BufferAction::Show(_) | BufferAction::HideOnly => ACTIVE_POLL,
        BufferAction::HideAndRelease => {
            if !matches!(input.window, WindowPresence::Absent)
                && input.source == Some(CaptureSource::Window)
                && input.enabled
                && !input.paused
                && input.mark_count > 0
            {
                ACTIVE_POLL
            } else {
                IDLE_POLL
            }
        }
    }
}

/// Thread-safe overlay configuration and active Tactical HUD marks shared across `Core`,
/// the Windows `DirectComposition` host thread, and MCP screenshot composition.
pub struct OverlayState {
    enabled: AtomicBool,
    generation: AtomicU64,
    marks: Mutex<Arc<Vec<Mark>>>,
    wake_lock: Mutex<u64>,
    wake_cond: Condvar,
}

impl OverlayState {
    /// Creates a new shared overlay state with initial `enabled` toggle and no marks.
    pub fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(enabled),
            generation: AtomicU64::new(1),
            marks: Mutex::new(Arc::new(Vec::new())),
            wake_lock: Mutex::new(0),
            wake_cond: Condvar::new(),
        })
    }

    /// Whether the user has enabled the Windows transparent game overlay.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Enables or disables the transparent overlay and wakes the host thread immediately.
    pub fn set_enabled(&self, enabled: bool) {
        let prev = self.enabled.swap(enabled, Ordering::AcqRel);
        if prev != enabled {
            self.bump_and_wake();
        }
    }

    /// Replaces the currently registered Tactical HUD marks and wakes the host thread.
    pub fn set_marks(&self, marks: Vec<Mark>) {
        let mut guard = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        if **guard == marks {
            return;
        }
        *guard = Arc::new(marks);
        drop(guard);
        self.bump_and_wake();
    }

    /// Clears all active overlay marks.
    pub fn clear(&self) {
        self.set_marks(Vec::new());
    }

    /// Returns a cloned vector of the currently active Tactical HUD marks.
    pub fn marks(&self) -> Vec<Mark> {
        let guard = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        (**guard).clone()
    }

    /// Returns a cheap `Arc` snapshot of the currently active marks without cloning them.
    pub fn marks_arc(&self) -> Arc<Vec<Mark>> {
        let guard = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&guard)
    }

    /// Returns whether any marks are currently registered.
    pub fn has_marks(&self) -> bool {
        let guard = self.marks.lock().unwrap_or_else(PoisonError::into_inner);
        !guard.is_empty()
    }

    /// Monotonically increasing revision counter bumped whenever marks or settings change.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Wakes the overlay host thread without altering marks (e.g. when reading is paused).
    pub fn notify(&self) {
        let mut seq = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *seq = seq.wrapping_add(1);
        self.wake_cond.notify_all();
    }

    fn bump_and_wake(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.notify();
    }

    #[cfg(windows)]
    fn wait_for_change(&self, last_seq: &mut u64, timeout: Duration) {
        let guard = self
            .wake_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *guard != *last_seq {
            *last_seq = *guard;
            return;
        }
        let (guard, _) = self
            .wake_cond
            .wait_timeout(guard, timeout)
            .unwrap_or_else(PoisonError::into_inner);
        *last_seq = *guard;
    }

    /// Builds an `OverlayCompositor` backed by this `OverlayState` for `LiveState` and MCP.
    pub fn compositor(self: &Arc<Self>) -> Arc<dyn OverlayCompositor> {
        Arc::new(SharedOverlayCompositor {
            state: Arc::clone(self),
        })
    }
}

struct SharedOverlayCompositor {
    state: Arc<OverlayState>,
}

impl OverlayCompositor for SharedOverlayCompositor {
    fn is_active(&self) -> bool {
        self.state.enabled() && self.state.has_marks()
    }

    fn composite(&self, base: &RgbImage, obs: &LiveObservation) -> OverlayComposition {
        let unsupported_source = obs
            .window
            .source
            .is_some_and(|src| src != CaptureSource::Window);
        let marks = self.state.marks_arc();
        if !self.state.enabled() || obs.paused || unsupported_source || marks.is_empty() {
            return OverlayComposition {
                image: base.clone(),
                overlay_active: false,
                overlay_meta: None,
            };
        }
        let Some(vp) = Viewport::new(base.width(), base.height()) else {
            return OverlayComposition {
                image: base.clone(),
                overlay_active: false,
                overlay_meta: None,
            };
        };

        let kinds: Vec<&'static str> = marks.iter().map(Mark::kind_name).collect();
        let (image, renderer_name) = composite_marks_onto_image(base, &vp, &marks);

        OverlayComposition {
            image,
            overlay_active: true,
            overlay_meta: Some(json!({
                "mark_count": marks.len(),
                "kinds": kinds,
                "renderer": renderer_name,
            })),
        }
    }
}

#[cfg(windows)]
fn composite_marks_onto_image(
    base: &RgbImage,
    vp: &Viewport,
    marks: &[Mark],
) -> (RgbImage, &'static str) {
    let Ok(bgra) = win::render_offscreen_bgra(vp, marks) else {
        return (base.clone(), "fallback");
    };
    let mut out = base.clone();
    blend_premultiplied_bgra(&mut out, &bgra);
    (out, "direct2d")
}

#[cfg(not(windows))]
fn composite_marks_onto_image(
    base: &RgbImage,
    _vp: &Viewport,
    _marks: &[Mark],
) -> (RgbImage, &'static str) {
    (base.clone(), "stub")
}

/// Blends a premultiplied BGRA8 buffer onto an opaque `RgbImage` in place (`source-over`).
pub fn blend_premultiplied_bgra(dst: &mut RgbImage, src_bgra: &[u8]) {
    let dst_raw = dst.as_mut();
    let pixels = (dst_raw.len() / 3).min(src_bgra.len() / 4);
    for idx in 0..pixels {
        let s = idx * 4;
        let a = src_bgra[s + 3];
        if a == 0 {
            continue;
        }
        let d = idx * 3;
        if a == 255 {
            dst_raw[d] = src_bgra[s + 2];
            dst_raw[d + 1] = src_bgra[s + 1];
            dst_raw[d + 2] = src_bgra[s];
            continue;
        }
        let inv = u16::from(255 - a);
        dst_raw[d] =
            src_bgra[s + 2].saturating_add(((u16::from(dst_raw[d]) * inv + 127) / 255) as u8);
        dst_raw[d + 1] =
            src_bgra[s + 1].saturating_add(((u16::from(dst_raw[d + 1]) * inv + 127) / 255) as u8);
        dst_raw[d + 2] =
            src_bgra[s].saturating_add(((u16::from(dst_raw[d + 2]) * inv + 127) / 255) as u8);
    }
}

/// Background host managing the Windows `DirectComposition` transparent overlay window.
///
/// On non-Windows platforms this is a zero-cost no-op handle.
pub struct OverlayHost {
    #[cfg(windows)]
    stop: Arc<AtomicBool>,
    #[cfg(windows)]
    state: Arc<OverlayState>,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl OverlayHost {
    /// Starts the dedicated overlay thread on Windows (no-op on other platforms).
    pub fn start(state: Arc<OverlayState>, live: LiveState) -> Self {
        #[cfg(windows)]
        {
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let thread_state = Arc::clone(&state);
            let thread = std::thread::Builder::new()
                .name("aoi-overlay".to_owned())
                .spawn(move || win::run_host_loop(&thread_state, &live, &thread_stop))
                .ok();
            Self {
                stop,
                state,
                thread,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (state, live);
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for OverlayHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.state.notify();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Tangent of the 10-degree Blue Archive card slant angle (`tan(10 deg)`).
#[cfg(any(windows, test))]
const TAN_10_DEG: f32 = 0.176_326_98;

/// Maximum width-to-height multiplier reserved for an overlay icon slot so wide sprites (such as
/// `146x116` SchaleDB icons) render at full target height while extreme ultra-wide assets cannot
/// blow up plate or list layouts.
#[cfg(any(windows, test))]
const MAX_ICON_ASPECT: f32 = 2.0;

/// Computes `(draw_w, draw_h)` fitting a `(bmp_w, bmp_h)` bitmap inside `(max_w, max_h)` while
/// preserving its native aspect ratio. Returns `(0.0, 0.0)` for zero, negative, or non-finite
/// dimensions.
#[cfg(any(windows, test))]
fn fit_aspect_size(max_w: f32, max_h: f32, bmp_w: u32, bmp_h: u32) -> (f32, f32) {
    if bmp_w == 0
        || bmp_h == 0
        || !max_w.is_finite()
        || !max_h.is_finite()
        || max_w <= 0.0
        || max_h <= 0.0
    {
        return (0.0, 0.0);
    }
    let scale = (max_w / bmp_w as f32).min(max_h / bmp_h as f32);
    (bmp_w as f32 * scale, bmp_h as f32 * scale)
}

/// Computes `(draw_w, draw_h)` for an overlay icon with target height `target_h`, preserving its
/// native aspect ratio and capping width at `target_h * MAX_ICON_ASPECT`.
#[cfg(any(windows, test))]
fn icon_size_for_height(target_h: f32, bmp_w: u32, bmp_h: u32) -> Option<(f32, f32)> {
    let (w, h) = fit_aspect_size(target_h * MAX_ICON_ASPECT, target_h, bmp_w, bmp_h);
    (w > 0.0 && h > 0.0).then_some((w, h))
}

/// Fits a `(bmp_w, bmp_h)` image into `(left, top, right, bottom)` preserving aspect ratio and
/// centering along the shorter axis. Returns a zero-area rect for degenerate inputs.
#[cfg(any(windows, test))]
fn fit_aspect_rect(
    (left, top, right, bottom): (f32, f32, f32, f32),
    bmp_w: u32,
    bmp_h: u32,
) -> (f32, f32, f32, f32) {
    if !left.is_finite() || !top.is_finite() || !right.is_finite() || !bottom.is_finite() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let box_w = (right - left).max(0.0);
    let box_h = (bottom - top).max(0.0);
    let (draw_w, draw_h) = fit_aspect_size(box_w, box_h, bmp_w, bmp_h);
    let dx = left + (box_w - draw_w) * 0.5;
    let dy = top + (box_h - draw_h) * 0.5;
    (dx, dy, dx + draw_w, dy + draw_h)
}

/// Inputs describing a single `Mark::Plate` for pure horizontal and vertical layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct PlateMetrics {
    ax: f32,
    ay: f32,
    height: f32,
    align: Align,
    scale: f32,
    text_w: f32,
    icon_px: Option<(u32, u32)>,
}

/// Computed slot coordinates for a single `Mark::Plate` so its dark-glass body, left accent bar,
/// optional aspect-preserving icon, and text never overlap.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct PlateLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    accent_bar: (f32, f32, f32, f32),
    accent_w: f32,
    icon: Option<(f32, f32, f32, f32)>,
    text_x: f32,
}

#[cfg(any(windows, test))]
fn compute_plate_layout(m: PlateMetrics) -> PlateLayout {
    let h = m.height.max(18.0);
    let accent_w = (4.5 * m.scale).max(3.0);
    let pad_left = (12.0 * m.scale).max(8.0);
    let pad_right = (14.0 * m.scale).max(8.0);

    let icon_size = m
        .icon_px
        .and_then(|(bw, bh)| icon_size_for_height(h * 0.68, bw, bh));
    let (icon_w, icon_gap) = match icon_size {
        Some((iw, _)) => (iw, 6.0 * m.scale),
        None => (0.0, 0.0),
    };

    let w = (pad_left + accent_w + icon_w + icon_gap + m.text_w.max(0.0) + pad_right).max(h * 1.4);
    let overhang = h * 0.5 * TAN_10_DEG;
    let left = match m.align {
        Align::Left => m.ax + overhang,
        Align::Center => m.ax - w * 0.5,
        Align::Right => m.ax - w - overhang,
    };
    let top = m.ay - h * 0.5;
    let bar_inset = (3.5 * m.scale).max(2.0);
    let bar_left = left + (4.0 * m.scale).max(2.0);
    let accent_bar = (
        bar_left,
        top + bar_inset,
        bar_left + accent_w,
        top + h - bar_inset,
    );

    let mut cursor_x = left + pad_left + accent_w;
    let icon = icon_size.map(|(iw, ih)| {
        let iy = top + (h - ih) * 0.5;
        let rect = (cursor_x, iy, cursor_x + iw, iy + ih);
        cursor_x += iw + icon_gap;
        rect
    });

    PlateLayout {
        left,
        top,
        width: w,
        height: h,
        accent_bar,
        accent_w,
        icon,
        text_x: cursor_x,
    }
}

/// Horizontal slot coordinates computed for a single `Mark::List` row so item icon, label,
/// optional coin icon, and right-aligned detail never overlap at any panel width or scale.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct ListRowLayout {
    bar: (f32, f32, f32, f32),
    item_icon: Option<(f32, f32, f32, f32)>,
    label_x: f32,
    label_w: f32,
    coin_icon: Option<(f32, f32, f32, f32)>,
    detail: Option<(f32, f32)>,
}

/// Inputs describing a single `Mark::List` row for pure horizontal layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct ListRowMetrics {
    x: f32,
    y: f32,
    width: f32,
    row_h: f32,
    scale: f32,
    item_icon_px: Option<(u32, u32)>,
    coin_icon_px: Option<(u32, u32)>,
    /// Shared detail column width across the list when aligning a coin icon column, or this row's
    /// own measured detail width when no row in the list displays a coin icon.
    detail_col_w: f32,
    has_detail: bool,
}

#[cfg(any(windows, test))]
fn compute_list_row_layout(m: ListRowMetrics) -> ListRowLayout {
    let bar_x = m.x + (8.0 * m.scale).max(5.0);
    let bar_w = (3.2 * m.scale).max(2.0);
    let bar_inset = (5.0 * m.scale).max(3.0);
    let bar = (
        bar_x,
        m.y + bar_inset,
        bar_x + bar_w,
        m.y + m.row_h - bar_inset,
    );
    let mut cursor_x = bar_x + bar_w + (7.0 * m.scale).max(4.0);

    let icon_target_h = m.row_h * 0.72;
    let item_icon = m
        .item_icon_px
        .and_then(|(bw, bh)| icon_size_for_height(icon_target_h, bw, bh))
        .map(|(iw, ih)| {
            let iy = m.y + (m.row_h - ih) * 0.5;
            let rect = (cursor_x, iy, cursor_x + iw, iy + ih);
            cursor_x += iw + (6.0 * m.scale).max(4.0);
            rect
        });

    let right_pad = (10.0 * m.scale).max(6.0);
    let right_edge = (m.x + m.width - right_pad).max(cursor_x);
    let max_detail_w = (m.width * 0.42).max(24.0 * m.scale);
    let reserved_detail_w = if m.detail_col_w > 0.0 {
        m.detail_col_w
            .min(max_detail_w)
            .min((right_edge - cursor_x).max(0.0))
    } else {
        0.0
    };
    let detail_x = right_edge - reserved_detail_w;
    let detail = (m.has_detail && reserved_detail_w > 0.0).then_some((detail_x, reserved_detail_w));

    let coin_gap_right = (5.0 * m.scale).max(3.0);
    let coin_gap_left = (6.0 * m.scale).max(4.0);
    let detail_gap = (6.0 * m.scale).max(4.0);
    let min_label_w = (16.0 * m.scale).max(16.0);

    let coin_size = m
        .coin_icon_px
        .and_then(|(bw, bh)| icon_size_for_height(icon_target_h, bw, bh));
    let (coin_icon, label_right) = if let Some((coin_w, coin_h)) = coin_size {
        let coin_right = if reserved_detail_w > 0.0 {
            detail_x - coin_gap_right
        } else {
            right_edge
        };
        let coin_left = coin_right - coin_w;
        if coin_left >= cursor_x + min_label_w + coin_gap_left {
            let cy = m.y + (m.row_h - coin_h) * 0.5;
            (
                Some((coin_left, cy, coin_right, cy + coin_h)),
                coin_left - coin_gap_left,
            )
        } else {
            let fallback_right = if reserved_detail_w > 0.0 {
                detail_x - detail_gap
            } else {
                right_edge
            };
            (None, fallback_right)
        }
    } else if m.has_detail && reserved_detail_w > 0.0 {
        (None, detail_x - detail_gap)
    } else {
        (None, right_edge)
    };

    let label_w = (label_right - cursor_x).max(0.0);
    ListRowLayout {
        bar,
        item_icon,
        label_x: cursor_x,
        label_w,
        coin_icon,
        detail,
    }
}

/// Inputs describing a single `Mark::Seek` scroll-guidance panel for pure layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct SeekMetrics {
    cx: f32,
    cy: f32,
    direction: Direction,
    scale: f32,
    vp_width: f32,
    vp_height: f32,
    rank_text_w: Option<f32>,
    label_text_w: f32,
    detail_text_w: Option<f32>,
}

/// Computed geometry for a single `Mark::Seek` dark-glass slanted scroll-seek panel so its
/// glowing double chevron, optional rank pill, stage label, and optional detail pill never
/// overlap or bleed outside the viewport.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct SeekLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    chevron_cx: f32,
    primary_chevron_y: f32,
    secondary_chevron_y: f32,
    chevron_half_w: f32,
    chevron_drop: f32,
    /// `-1.0` for `Direction::Up` (tips point upward), `+1.0` for `Direction::Down`.
    chevron_dir: f32,
    row_top: f32,
    row_h: f32,
    rank_pill: Option<(f32, f32, f32, f32)>,
    label_x: f32,
    label_w: f32,
    detail_pill: Option<(f32, f32, f32, f32)>,
}

#[cfg(any(windows, test))]
fn compute_seek_layout(m: SeekMetrics) -> SeekLayout {
    let scale = m.scale.max(0.25);
    let height = (78.0 * scale).max(48.0);
    let row_h = (30.0 * scale).max(20.0);
    let rank_pill_h = (26.0 * scale).max(17.0);
    let rank_pad_x = (8.0 * scale).max(5.0);
    let detail_pill_h = (24.0 * scale).max(16.0);
    let detail_pad_x = (9.0 * scale).max(5.0);
    let gap = (9.0 * scale).max(5.0);

    let rank_w = m
        .rank_text_w
        .map(|tw| (tw.max(0.0) + rank_pad_x * 2.0).max(rank_pill_h * 1.25));
    let label_w = m.label_text_w.max(12.0 * scale);
    let detail_w = m
        .detail_text_w
        .map(|tw| (tw.max(0.0) + detail_pad_x * 2.0).max(detail_pill_h * 1.5));

    let content_w = rank_w.map_or(0.0, |w| w + gap) + label_w + detail_w.map_or(0.0, |w| gap + w);
    let pad_x = (22.0 * scale).max(14.0);
    let min_w = (156.0 * scale).max(98.0);
    let width = (content_w + pad_x * 2.0).max(min_w);

    let overhang = height * 0.5 * TAN_10_DEG;
    let edge = (10.0 * scale).max(4.0);
    let min_left = edge + overhang;
    let max_left = (m.vp_width - edge - overhang - width).max(min_left);
    let left = (m.cx - width * 0.5).clamp(min_left, max_left);

    let max_top = (m.vp_height - edge - height).max(edge);
    let top = (m.cy - height * 0.5).clamp(edge, max_top);
    let panel_cx = left + width * 0.5;

    let chevron_half_w = (24.0 * scale).max(13.0);
    let chevron_drop = (8.5 * scale).max(5.0);
    let chevron_step = (10.0 * scale).max(6.0);
    let row_pad_y = (9.0 * scale).max(5.0);
    let is_up = m.direction == Direction::Up;
    let (chevron_dir, primary_chevron_y, secondary_chevron_y, row_top) = if is_up {
        let primary = top + height * 0.33;
        (
            -1.0,
            primary,
            primary - chevron_step,
            top + height - row_h - row_pad_y,
        )
    } else {
        let primary = top + height * 0.67;
        (1.0, primary, primary + chevron_step, top + row_pad_y)
    };

    let mut cursor = panel_cx - content_w * 0.5;
    let rank_pill = rank_w.map(|rw| {
        let py = row_top + (row_h - rank_pill_h) * 0.5;
        let rect = (cursor, py, cursor + rw, py + rank_pill_h);
        cursor += rw + gap;
        rect
    });
    let label_x = cursor;
    cursor += label_w;
    let detail_pill = detail_w.map(|dw| {
        cursor += gap;
        let py = row_top + (row_h - detail_pill_h) * 0.5;
        (cursor, py, cursor + dw, py + detail_pill_h)
    });

    SeekLayout {
        left,
        top,
        width,
        height,
        chevron_cx: panel_cx,
        primary_chevron_y,
        secondary_chevron_y,
        chevron_half_w,
        chevron_drop,
        chevron_dir,
        row_top,
        row_h,
        rank_pill,
        label_x,
        label_w,
        detail_pill,
    }
}

/// Inputs describing a `Mark::StockTable` for pure pixel-space layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct StockTableMetrics {
    left: f32,
    bottom: f32,
    width: f32,
    row_count: usize,
    col_count: usize,
    scale: f32,
}

/// Computed bounds for a single rarity-tier cell inside a `Mark::StockTable` row.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct StockTierCellLayout {
    rect: (f32, f32, f32, f32),
    single: (f32, f32),
    pair_left: (f32, f32),
    pair_slash: (f32, f32),
    pair_right: (f32, f32),
}

/// Computed slot coordinates for a single row inside a `Mark::StockTable`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq)]
struct StockTableRowLayout {
    top: f32,
    height: f32,
    icon_box: (f32, f32, f32, f32),
    tiers: Vec<StockTierCellLayout>,
}

/// Computed panel, accent bar, and per-row slot geometry for a `Mark::StockTable` so icons,
/// rarity-tier cells, and paired `BD / note` splits never overlap at any resolution.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq)]
struct StockTableLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    accent_bar: (f32, f32, f32, f32),
    rows: Vec<StockTableRowLayout>,
}

#[cfg(any(windows, test))]
fn compute_stock_table_layout(m: StockTableMetrics) -> Option<StockTableLayout> {
    if m.row_count == 0
        || m.col_count == 0
        || !m.scale.is_finite()
        || m.scale <= 0.0
        || m.width <= 0.0
    {
        return None;
    }
    let scale = m.scale;
    let row_h = (STOCK_TABLE_ROW_H * scale).max(10.0);
    let row_gap = (STOCK_TABLE_ROW_GAP * scale).max(1.0);
    let pad_y = (STOCK_TABLE_PAD_Y * scale).max(2.0);
    let height = pad_y * 2.0
        + (m.row_count as f32) * row_h
        + (m.row_count.saturating_sub(1) as f32) * row_gap;
    let top = m.bottom - height;

    let bar_x = m.left + (4.0 * scale).max(2.0);
    let bar_w = (3.0 * scale).max(2.0);
    let bar_inset_y = (4.0 * scale).max(2.0);
    let accent_bar = (
        bar_x,
        top + bar_inset_y,
        bar_x + bar_w,
        m.bottom - bar_inset_y,
    );

    let icon_col_left = bar_x + bar_w + (4.0 * scale).max(2.0);
    let icon_col_w = (28.0 * scale).max(14.0);
    let icon_gap = (5.0 * scale).max(2.0);
    let pad_right = (7.0 * scale).max(4.0);
    let col_gap = (3.0 * scale).max(1.5);

    let grid_left = icon_col_left + icon_col_w + icon_gap;
    let grid_right = (m.left + m.width - pad_right).max(grid_left + 16.0);
    let total_gaps = col_gap * (m.col_count.saturating_sub(1) as f32);
    let tier_w = ((grid_right - grid_left) - total_gaps).max(12.0) / (m.col_count as f32);
    let cell_pad_x = (5.0 * scale).min(tier_w * 0.12).max(2.0);
    let slash_w = (14.0 * scale).min(tier_w * 0.18).max(7.0);
    let icon_pad_y = (2.0 * scale).max(1.0);

    let mut rows = Vec::with_capacity(m.row_count);
    for r in 0..m.row_count {
        let ry = top + pad_y + (r as f32) * (row_h + row_gap);
        let icon_box = (
            icon_col_left,
            ry + icon_pad_y,
            icon_col_left + icon_col_w,
            ry + row_h - icon_pad_y,
        );
        let tiers = (0..m.col_count)
            .map(|t| {
                let cx0 = grid_left + (t as f32) * (tier_w + col_gap);
                let cx1 = cx0 + tier_w;
                let inner_l = cx0 + cell_pad_x;
                let inner_r = (cx1 - cell_pad_x).max(inner_l + 1.0);
                let mid_x = f32::midpoint(cx0, cx1);
                let slash_l = (mid_x - slash_w * 0.5).max(inner_l);
                let slash_r = (mid_x + slash_w * 0.5).min(inner_r);
                StockTierCellLayout {
                    rect: (cx0, ry, cx1, ry + row_h),
                    single: (inner_l, (inner_r - inner_l).max(1.0)),
                    pair_left: (inner_l, (slash_l - inner_l).max(1.0)),
                    pair_slash: (slash_l, (slash_r - slash_l).max(1.0)),
                    pair_right: (slash_r, (inner_r - slash_r).max(1.0)),
                }
            })
            .collect();
        rows.push(StockTableRowLayout {
            top: ry,
            height: row_h,
            icon_box,
            tiers,
        });
    }

    Some(StockTableLayout {
        left: m.left,
        top,
        width: m.width,
        height,
        accent_bar,
        rows,
    })
}

/// Inputs describing a `Mark::CountGrid` for pure pixel-space layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct CountGridMetrics {
    right: f32,
    bottom: f32,
    col_count: usize,
    row_count: usize,
    has_header: bool,
    group_size: usize,
    scale: f32,
}

/// Computed slot coordinates for one cell `(col, row)` inside a `Mark::CountGrid`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct CountGridCellLayout {
    icon_box: (f32, f32, f32, f32),
    text_x: f32,
    text_w: f32,
    row_top: f32,
    row_h: f32,
}

/// Computed panel, accent bar, dividers, column headers, and per-cell geometry for a
/// bottom-right anchored `Mark::CountGrid`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq)]
struct CountGridLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    accent_bar: (f32, f32, f32, f32),
    header_y: Option<(f32, f32)>,
    header_rule_y: Option<f32>,
    col_headers: Vec<(f32, f32)>,
    col_dividers_x: Vec<f32>,
    group_dividers_y: Vec<f32>,
    /// Indexed as `cells[col][row]`.
    cells: Vec<Vec<CountGridCellLayout>>,
}

#[cfg(any(windows, test))]
fn compute_count_grid_rows(
    rows_top: f32,
    row_count: usize,
    row_h: f32,
    row_gap: f32,
    group_size: usize,
    group_gap: f32,
) -> (Vec<f32>, Vec<f32>) {
    let mut row_tops = Vec::with_capacity(row_count);
    let mut group_dividers_y = Vec::new();
    let mut ry = rows_top;
    for r in 0..row_count {
        if r > 0 {
            ry += row_gap;
            if group_size > 0 && r.is_multiple_of(group_size) {
                group_dividers_y.push(ry + group_gap * 0.5 - row_gap * 0.5);
                ry += group_gap;
            }
        }
        row_tops.push(ry);
        ry += row_h;
    }
    (row_tops, group_dividers_y)
}

#[cfg(any(windows, test))]
struct CountGridColumns {
    headers: Vec<(f32, f32)>,
    dividers_x: Vec<f32>,
    cells: Vec<Vec<CountGridCellLayout>>,
}

#[cfg(any(windows, test))]
fn compute_count_grid_columns(
    grid_left: f32,
    col_count: usize,
    col_w: f32,
    col_gap: f32,
    row_tops: &[f32],
    row_h: f32,
    scale: f32,
) -> CountGridColumns {
    let icon_w = (26.0 * scale).min(col_w * 0.36).max(12.0);
    let icon_gap = (4.0 * scale).max(2.0);
    let icon_pad_y = (1.0 * scale).max(1.0);
    let mut headers = Vec::with_capacity(col_count);
    let mut dividers_x = Vec::with_capacity(col_count.saturating_sub(1));
    let mut cells = Vec::with_capacity(col_count);
    for c in 0..col_count {
        let cx = grid_left + (c as f32) * (col_w + col_gap);
        headers.push((cx, col_w));
        if c + 1 < col_count {
            dividers_x.push(cx + col_w + col_gap * 0.5);
        }
        let text_x = cx + icon_w + icon_gap;
        let text_w = (cx + col_w - text_x).max(8.0);
        let col_cells = row_tops
            .iter()
            .map(|&row_top| CountGridCellLayout {
                icon_box: (
                    cx,
                    row_top + icon_pad_y,
                    cx + icon_w,
                    row_top + row_h - icon_pad_y,
                ),
                text_x,
                text_w,
                row_top,
                row_h,
            })
            .collect();
        cells.push(col_cells);
    }
    CountGridColumns {
        headers,
        dividers_x,
        cells,
    }
}

#[cfg(any(windows, test))]
fn compute_count_grid_layout(m: CountGridMetrics) -> Option<CountGridLayout> {
    if m.col_count == 0 || m.row_count == 0 || !m.scale.is_finite() || m.scale <= 0.0 {
        return None;
    }
    let scale = m.scale;
    let left_chrome = (COUNT_GRID_LEFT_CHROME * scale).max(6.0);
    let pad_right = (COUNT_GRID_PAD_RIGHT * scale).max(4.0);
    let col_w = (COUNT_GRID_COL_W * scale).max(36.0);
    let col_gap = (COUNT_GRID_COL_GAP * scale).max(4.0);
    let pad_y = (COUNT_GRID_PAD_Y * scale).max(2.0);
    let header_h = (COUNT_GRID_HEADER_H * scale).max(11.0);
    let header_gap = (COUNT_GRID_HEADER_GAP * scale).max(1.5);
    let row_h = (COUNT_GRID_ROW_H * scale).max(12.0);
    let row_gap = (COUNT_GRID_ROW_GAP * scale).max(1.0);
    let group_gap = (COUNT_GRID_GROUP_GAP * scale).max(2.0);

    let width = left_chrome
        + (m.col_count as f32) * col_w
        + (m.col_count.saturating_sub(1) as f32) * col_gap
        + pad_right;
    let header_band = if m.has_header {
        header_h + header_gap
    } else {
        0.0
    };
    let group_breaks = if m.group_size > 0 && m.row_count > m.group_size {
        (m.row_count - 1) / m.group_size
    } else {
        0
    };
    let height = pad_y * 2.0
        + header_band
        + (m.row_count as f32) * row_h
        + (m.row_count.saturating_sub(1) as f32) * row_gap
        + (group_breaks as f32) * group_gap;

    let left = m.right - width;
    let top = m.bottom - height;
    let bar_x = left + (4.0 * scale).max(2.0);
    let bar_w = (3.0 * scale).max(2.0);
    let bar_inset_y = (4.0 * scale).max(2.0);
    let accent_bar = (
        bar_x,
        top + bar_inset_y,
        bar_x + bar_w,
        m.bottom - bar_inset_y,
    );
    let header_y = m.has_header.then_some((top + pad_y, header_h));
    let header_rule_y = m
        .has_header
        .then_some(top + pad_y + header_h + header_gap * 0.5);

    let (row_tops, group_dividers_y) = compute_count_grid_rows(
        top + pad_y + header_band,
        m.row_count,
        row_h,
        row_gap,
        m.group_size,
        group_gap,
    );
    let cols = compute_count_grid_columns(
        left + left_chrome,
        m.col_count,
        col_w,
        col_gap,
        &row_tops,
        row_h,
        scale,
    );

    Some(CountGridLayout {
        left,
        top,
        width,
        height,
        accent_bar,
        header_y,
        header_rule_y,
        col_headers: cols.headers,
        col_dividers_x: cols.dividers_x,
        group_dividers_y,
        cells: cols.cells,
    })
}

/// Inputs describing a `Mark::StudentGrid` for pure pixel-space layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct StudentGridMetrics {
    left: f32,
    bottom: f32,
    col_count: usize,
    tile_count: usize,
    has_header: bool,
    scale: f32,
}

/// Computed slot coordinates for one student portrait tile inside a `Mark::StudentGrid`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct StudentGridTileLayout {
    rect: (f32, f32, f32, f32),
    icon_box: (f32, f32, f32, f32),
    star_center: (f32, f32),
    star_size: f32,
    count_rect: (f32, f32, f32, f32),
}

/// Computed panel, accent bar, header, and per-tile geometry for a bottom-left anchored
/// `Mark::StudentGrid`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq)]
struct StudentGridLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    accent_bar: (f32, f32, f32, f32),
    header: Option<(f32, f32, f32, f32)>,
    header_rule_y: Option<f32>,
    tiles: Vec<StudentGridTileLayout>,
}

#[cfg(any(windows, test))]
fn compute_student_grid_tile(
    tx: f32,
    ty: f32,
    tile_w: f32,
    tile_h: f32,
    scale: f32,
) -> StudentGridTileLayout {
    let pad_x = (3.0 * scale).max(1.5);
    let pad_top = (2.0 * scale).max(1.0);
    let pad_bot = (2.0 * scale).max(1.0);
    let strip_h = (25.0 * scale).min(tile_h * 0.34).max(12.0);
    let icon_gap = (1.5 * scale).max(1.0);
    let strip_top = ty + tile_h - pad_bot - strip_h;
    let icon_bottom = (strip_top - icon_gap).max(ty + pad_top + 8.0);
    let icon_pad_x = (2.0 * scale).max(1.0);

    let star_size = (24.0 * scale)
        .min(strip_h - 1.0)
        .min(tile_w * 0.34)
        .max(10.0);
    let star_center = (
        tx + pad_x + star_size * 0.5,
        strip_top + strip_h * 0.5 + 0.6 * scale,
    );
    let count_gap = (2.0 * scale).max(1.0);
    let count_x = tx + pad_x + star_size + count_gap;
    let count_w = (tx + tile_w - pad_x - count_x).max(8.0);

    StudentGridTileLayout {
        rect: (tx, ty, tx + tile_w, ty + tile_h),
        icon_box: (
            tx + icon_pad_x,
            ty + pad_top,
            tx + tile_w - icon_pad_x,
            icon_bottom,
        ),
        star_center,
        star_size,
        count_rect: (count_x, strip_top, count_x + count_w, strip_top + strip_h),
    }
}

#[cfg(any(windows, test))]
fn compute_student_grid_layout(m: StudentGridMetrics) -> Option<StudentGridLayout> {
    if m.col_count == 0 || m.tile_count == 0 || !m.scale.is_finite() || m.scale <= 0.0 {
        return None;
    }
    let scale = m.scale;
    let cols = m.col_count.min(m.tile_count);
    let rows = m.tile_count.div_ceil(cols);

    let left_chrome = (STUDENT_GRID_LEFT_CHROME * scale).max(6.0);
    let pad_right = (STUDENT_GRID_PAD_RIGHT * scale).max(4.0);
    let tile_w = (STUDENT_GRID_TILE_W * scale).max(38.0);
    let tile_h = (STUDENT_GRID_TILE_H * scale).max(42.0);
    let col_gap = (STUDENT_GRID_COL_GAP * scale).max(2.0);
    let row_gap = (STUDENT_GRID_ROW_GAP * scale).max(2.0);
    let pad_y = (STUDENT_GRID_PAD_Y * scale).max(2.0);
    let header_h = (STUDENT_GRID_HEADER_H * scale).max(11.0);
    let header_gap = (STUDENT_GRID_HEADER_GAP * scale).max(1.5);

    let raw_width = left_chrome
        + (cols as f32) * tile_w
        + (cols.saturating_sub(1) as f32) * col_gap
        + pad_right;
    let width = if m.has_header {
        raw_width.max(STUDENT_GRID_MIN_TITLE_W * scale)
    } else {
        raw_width
    };
    let header_band = if m.has_header {
        header_h + header_gap
    } else {
        0.0
    };
    let height = pad_y * 2.0
        + header_band
        + (rows as f32) * tile_h
        + (rows.saturating_sub(1) as f32) * row_gap;

    let left = m.left;
    let top = m.bottom - height;
    let bar_x = left + (4.0 * scale).max(2.0);
    let bar_w = (3.0 * scale).max(2.0);
    let bar_inset_y = (4.0 * scale).max(2.0);
    let accent_bar = (
        bar_x,
        top + bar_inset_y,
        bar_x + bar_w,
        m.bottom - bar_inset_y,
    );
    let grid_left = left + left_chrome;
    let header = m.has_header.then_some((
        grid_left,
        top + pad_y,
        (width - left_chrome - pad_right).max(16.0),
        header_h,
    ));
    let header_rule_y = m
        .has_header
        .then_some(top + pad_y + header_h + header_gap * 0.5);

    let grid_top = top + pad_y + header_band;
    let mut tiles = Vec::with_capacity(m.tile_count);
    for idx in 0..m.tile_count {
        let r = idx / cols;
        let c = idx % cols;
        let tx = grid_left + (c as f32) * (tile_w + col_gap);
        let ty = grid_top + (r as f32) * (tile_h + row_gap);
        tiles.push(compute_student_grid_tile(tx, ty, tile_w, tile_h, scale));
    }

    Some(StudentGridLayout {
        left,
        top,
        width,
        height,
        accent_bar,
        header,
        header_rule_y,
        tiles,
    })
}

/// Inputs describing a centered `Mark::ElephBadge` pill for pure pixel-space layout computation.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy)]
struct ElephBadgeMetrics {
    cx: f32,
    cy: f32,
    max_width: f32,
    text_w: f32,
    scale: f32,
}

/// Computed pill, star badge, and held-count slot coordinates for a `Mark::ElephBadge`.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq)]
struct ElephBadgeLayout {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    star_center: (f32, f32),
    star_size: f32,
    count_rect: (f32, f32, f32, f32),
}

#[cfg(any(windows, test))]
fn compute_eleph_badge_layout(m: ElephBadgeMetrics) -> Option<ElephBadgeLayout> {
    if !m.cx.is_finite()
        || !m.cy.is_finite()
        || !m.max_width.is_finite()
        || !m.scale.is_finite()
        || m.max_width <= 0.0
        || m.scale <= 0.0
    {
        return None;
    }
    let scale = m.scale;
    let height = (ELEPH_BADGE_HEIGHT * scale).max(16.0);
    let pad_x = (7.0 * scale).max(4.0);
    let gap = (4.0 * scale).max(2.0);
    let star_size = (22.0 * scale).min(height - 3.0).max(11.0);
    let text_w = m.text_w.max(0.0);
    let min_w = (star_size + pad_x * 2.0 + gap + (8.0 * scale).max(6.0)).min(m.max_width);
    let width = (pad_x + star_size + gap + text_w + pad_x)
        .max(min_w)
        .min(m.max_width);
    let left = m.cx - width * 0.5;
    let top = m.cy - height * 0.5;
    let star_center = (left + pad_x + star_size * 0.5, m.cy + 0.4 * scale);
    let count_x = left + pad_x + star_size + gap;
    let count_w = (left + width - pad_x - count_x).max(6.0);

    Some(ElephBadgeLayout {
        left,
        top,
        width,
        height,
        star_center,
        star_size,
        count_rect: (count_x, top, count_x + count_w, top + height),
    })
}

#[cfg(windows)]
mod win {
    use std::{
        collections::HashMap,
        ffi::c_void,
        mem::ManuallyDrop,
        ptr::{null, null_mut},
        sync::{
            OnceLock,
            atomic::{AtomicBool, Ordering},
        },
        time::Instant,
    };

    use windows::{
        Win32::{
            Foundation::{HMODULE, HWND},
            Graphics::{
                Direct2D::{
                    Common::{
                        D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
                        D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
                        D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT,
                    },
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
                    D2D1_CAP_STYLE_ROUND, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                    D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINE_JOIN_ROUND, D2D1_ROUNDED_RECT,
                    D2D1_STROKE_STYLE_PROPERTIES1, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
                    ID2D1Factory1, ID2D1PathGeometry1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
                },
                Direct3D::{
                    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
                    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
                    D3D_FEATURE_LEVEL_11_1,
                },
                Direct3D11::{
                    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
                    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
                    ID3D11Texture2D,
                },
                DirectComposition::{
                    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget,
                    IDCompositionVisual,
                },
                DirectWrite::{
                    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
                    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE,
                    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
                    IDWriteTextFormat, IDWriteTextLayout,
                },
                Dxgi::{
                    Common::{
                        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
                    },
                    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
                    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIFactory2,
                    IDXGISurface, IDXGISwapChain1,
                },
            },
        },
        core::{BOOL, Interface, PCWSTR},
    };
    use windows_numerics::{Matrix3x2, Vector2};
    use windows_sys::Win32::{
        Foundation::{HWND as SYS_HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE, MSG, PM_REMOVE,
                PeekMessageW, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
                SetWindowPos, ShowWindow, TranslateMessage, WM_MOUSEACTIVATE, WM_NCHITTEST,
                WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    };

    use super::{
        BufferAction, BufferLifecycle, CountGridMetrics, ElephBadgeMetrics, ListRowMetrics,
        OverlayPlacement, OverlayState, PlateMetrics, SeekMetrics, StockTableMetrics,
        StudentGridMetrics, TAN_10_DEG, TargetPlatform, VisibilityInput, WindowPresence,
        compute_count_grid_layout, compute_eleph_badge_layout, compute_list_row_layout,
        compute_plate_layout, compute_seek_layout, compute_stock_table_layout,
        compute_student_grid_layout, fit_aspect_rect, host_poll_delay,
    };
    use crate::{
        guide::{
            Align, CountColumn, Direction, ELEPH_BADGE_HEIGHT, LIST_HEADER_H, LIST_PAD_BOTTOM,
            LIST_ROW_H, ListItem, Mark, Role, Shape, StarBadge, StockCell, StockRow, StockValue,
            StudentTile, Viewport,
        },
        live::{CaptureSource, LiveState},
        watch::window as game_window,
    };

    /// Preferred Windows UI font family supporting crisp Japanese and tabular numeric glyphs.
    const FONT_FAMILY_UTF16: &[u16] = &[
        b'Y' as u16,
        b'u' as u16,
        b' ' as u16,
        b'G' as u16,
        b'o' as u16,
        b't' as u16,
        b'h' as u16,
        b'i' as u16,
        b'c' as u16,
        b' ' as u16,
        b'U' as u16,
        b'I' as u16,
        0,
    ];
    const LOCALE_JA_JP_UTF16: &[u16] = &[
        b'j' as u16,
        b'a' as u16,
        b'-' as u16,
        b'J' as u16,
        b'P' as u16,
        0,
    ];
    const WINDOW_CLASS_UTF16: &[u16] = &[
        b'A' as u16,
        b'o' as u16,
        b'i' as u16,
        b'D' as u16,
        b'C' as u16,
        b'o' as u16,
        b'm' as u16,
        b'p' as u16,
        b'O' as u16,
        b'v' as u16,
        b'e' as u16,
        b'r' as u16,
        b'l' as u16,
        b'a' as u16,
        b'y' as u16,
        0,
    ];

    /// Dark tactical navy glass background `(R, G, B)` in linear-like sRGB float `[0, 1]`.
    const DARK_GLASS_RGB: (f32, f32, f32) = (11.0 / 255.0, 20.0 / 255.0, 36.0 / 255.0);
    /// Deep contrast rim color around glowing Tactical HUD borders.
    const CONTRAST_RIM_RGB: (f32, f32, f32) = (8.0 / 255.0, 14.0 / 255.0, 26.0 / 255.0);
    /// Crisp off-white text color for high legibility on dark glass.
    const TEXT_WHITE: D2D1_COLOR_F = D2D1_COLOR_F {
        r: 244.0 / 255.0,
        g: 248.0 / 255.0,
        b: 1.0,
        a: 0.98,
    };
    /// Muted cool-grey text color for purchased ("済") reservation rows on dark glass.
    /// Keeps >= 4.5:1 WCAG AA contrast against `DARK_GLASS_RGB` while visually receding behind
    /// unpurchased `TEXT_WHITE` rows.
    const TEXT_MUTED: D2D1_COLOR_F = D2D1_COLOR_F {
        r: 142.0 / 255.0,
        g: 152.0 / 255.0,
        b: 166.0 / 255.0,
        a: 0.92,
    };

    /// Four rarity-tier cell tints on dark glass matching DESIGN.md's Sumi tier palette
    /// (`N` grey, `R` blue, `SR` dark gold, `SSR` dark purple). Every `stock_value_color`
    /// maintains >= 5.25:1 WCAG AA contrast over these cells even atop pure-white game cards.
    const TIER_CELL_RGB: [(f32, f32, f32); 4] = [
        (42.0 / 255.0, 46.0 / 255.0, 54.0 / 255.0),
        (24.0 / 255.0, 44.0 / 255.0, 68.0 / 255.0),
        (58.0 / 255.0, 46.0 / 255.0, 8.0 / 255.0),
        (58.0 / 255.0, 30.0 / 255.0, 92.0 / 255.0),
    ];

    const STOCK_UNREAD_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
        r: 168.0 / 255.0,
        g: 178.0 / 255.0,
        b: 192.0 / 255.0,
        a: 0.94,
    };
    const STOCK_SLASH_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
        r: 148.0 / 255.0,
        g: 162.0 / 255.0,
        b: 180.0 / 255.0,
        a: 0.90,
    };

    /// High-contrast semantic ink color for a `Role` on dark glass / tinted cells.
    const fn stock_role_color(role: Role) -> D2D1_COLOR_F {
        match role {
            Role::Urgent => D2D1_COLOR_F {
                r: 1.0,
                g: 118.0 / 255.0,
                b: 128.0 / 255.0,
                a: 0.98,
            },
            Role::Recommend => D2D1_COLOR_F {
                r: 112.0 / 255.0,
                g: 198.0 / 255.0,
                b: 1.0,
                a: 0.98,
            },
            Role::Good => D2D1_COLOR_F {
                r: 112.0 / 255.0,
                g: 232.0 / 255.0,
                b: 152.0 / 255.0,
                a: 0.98,
            },
            Role::Warn => D2D1_COLOR_F {
                r: 1.0,
                g: 204.0 / 255.0,
                b: 72.0 / 255.0,
                a: 0.98,
            },
            Role::Pick => D2D1_COLOR_F {
                r: 1.0,
                g: 128.0 / 255.0,
                b: 182.0 / 255.0,
                a: 0.98,
            },
            Role::Neutral | Role::TierN | Role::TierR | Role::TierSr | Role::TierSsr => TEXT_WHITE,
        }
    }

    /// High-contrast semantic ink color for a `StockValue` inside a tinted rarity-tier cell.
    const fn stock_value_color(val: &StockValue) -> D2D1_COLOR_F {
        if val.unread {
            return STOCK_UNREAD_COLOR;
        }
        stock_role_color(val.role)
    }

    const fn role_rgb(role: Role) -> (f32, f32, f32) {
        match role {
            Role::Recommend => (0.0, 212.0 / 255.0, 1.0),
            Role::Pick => (1.0, 77.0 / 255.0, 148.0 / 255.0),
            Role::Urgent => (1.0, 59.0 / 255.0, 78.0 / 255.0),
            Role::Warn => (1.0, 196.0 / 255.0, 46.0 / 255.0),
            Role::Good => (56.0 / 255.0, 224.0 / 255.0, 123.0 / 255.0),
            Role::Neutral => (127.0 / 255.0, 168.0 / 255.0, 214.0 / 255.0),
            Role::TierN => (168.0 / 255.0, 178.0 / 255.0, 192.0 / 255.0),
            Role::TierR => (48.0 / 255.0, 160.0 / 255.0, 1.0),
            Role::TierSr => (1.0, 200.0 / 255.0, 42.0 / 255.0),
            Role::TierSsr => (186.0 / 255.0, 110.0 / 255.0, 1.0),
        }
    }

    const fn rgba((r, g, b): (f32, f32, f32), a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r, g, b, a }
    }

    /// High-contrast text ink for solid role-colored badges and seek rank pills (>= 4.5:1 WCAG AA).
    const fn badge_ink(role: Role) -> D2D1_COLOR_F {
        match role {
            Role::Recommend
            | Role::Warn
            | Role::Good
            | Role::TierN
            | Role::TierR
            | Role::TierSr
            | Role::TierSsr => rgba(CONTRAST_RIM_RGB, 0.96),
            Role::Pick | Role::Urgent | Role::Neutral => TEXT_WHITE,
        }
    }

    /// Builds a 10-degree forward-leaning horizontal skew matrix centered at `center_y`.
    const fn skew_10_deg(center_y: f32) -> Matrix3x2 {
        Matrix3x2 {
            M11: 1.0,
            M12: 0.0,
            M21: -TAN_10_DEG,
            M22: 1.0,
            M31: center_y * TAN_10_DEG,
            M32: 0.0,
        }
    }

    /// Creates a D3D11 device with `D3D11_CREATE_DEVICE_BGRA_SUPPORT` (hardware first, WARP fallback).
    fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut device = None;
            let mut context = None;
            let mut level = D3D_FEATURE_LEVEL::default();
            // SAFETY: Output pointers are valid local options; flags enable BGRA for Direct2D.
            let hr = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&raw mut device),
                    Some(&raw mut level),
                    Some(&raw mut context),
                )
            };
            if hr.is_ok()
                && let (Some(dev), Some(ctx)) = (device, context)
            {
                return Ok((dev, ctx));
            }
        }
        Err("D3D11CreateDevice failed for both hardware and WARP adapters".to_owned())
    }

    #[derive(Clone, Copy)]
    struct PlateSpec<'a> {
        pos: (f32, f32),
        height: f32,
        align: Align,
        role: Role,
        icon_name: Option<&'a str>,
        text: &'a str,
    }

    #[derive(Clone, Copy)]
    struct ArrowSpec<'a> {
        pos: (f32, f32),
        size: f32,
        direction: Direction,
        role: Role,
        label: Option<&'a str>,
    }

    #[derive(Clone, Copy)]
    struct SeekSpec<'a> {
        pos: (f32, f32),
        direction: Direction,
        role: Role,
        rank: Option<u8>,
        label: &'a str,
        detail: Option<&'a str>,
    }

    #[derive(Clone, Copy)]
    struct SeekPillSpec<'a> {
        rect: (f32, f32, f32, f32),
        text: &'a str,
        font_size: f32,
        fill: D2D1_COLOR_F,
        border: D2D1_COLOR_F,
        ink: D2D1_COLOR_F,
    }

    #[derive(Clone, Copy)]
    struct ListRowDraw {
        x: f32,
        y: f32,
        width: f32,
        row_h: f32,
        scale: f32,
        detail_col_w: f32,
    }

    #[derive(Clone, Copy)]
    struct StudentGridSpec<'a> {
        bottom_left: (f32, f32),
        title: &'a str,
        overflow: Option<&'a str>,
        role: Role,
        columns: usize,
        tiles: &'a [StudentTile],
    }

    #[derive(Clone, Copy)]
    struct ElephBadgeSpec<'a> {
        center: (f32, f32),
        max_width: f32,
        star: StarBadge,
        count: &'a str,
        count_unread: bool,
        done: bool,
    }

    /// Shared GPU Direct2D + DirectWrite Tactical HUD renderer used by both the live
    /// `DirectComposition` swapchain and the offscreen MCP/test render target.
    pub(crate) struct D2DRenderer {
        d2d_factory: ID2D1Factory1,
        _d2d_device: ID2D1Device,
        d2d_context: ID2D1DeviceContext,
        dwrite_factory: IDWriteFactory,
        brush: ID2D1SolidColorBrush,
        round_stroke: ID2D1StrokeStyle,
        format_cache: HashMap<(u32, bool, u8), IDWriteTextFormat>,
        icon_cache: HashMap<String, Option<ID2D1Bitmap1>>,
    }

    impl D2DRenderer {
        pub(crate) fn new(dxgi_device: &IDXGIDevice) -> Result<Self, String> {
            // SAFETY: Single-threaded D2D1 factory creation with no custom options.
            let d2d_factory: ID2D1Factory1 =
                unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                    .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            // SAFETY: `dxgi_device` was created with `D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
            let d2d_device: ID2D1Device = unsafe { d2d_factory.CreateDevice(dxgi_device) }
                .map_err(|e| format!("ID2D1Factory1::CreateDevice failed: {e}"))?;
            // SAFETY: Device is valid; default single-threaded context options.
            let d2d_context =
                unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
                    .map_err(|e| format!("ID2D1Device::CreateDeviceContext failed: {e}"))?;
            // SAFETY: Setting 96 DPI (1 DIP == 1 physical pixel) and grayscale text AA for
            // transparent premultiplied surfaces.
            unsafe {
                d2d_context.SetDpi(96.0, 96.0);
                d2d_context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                d2d_context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            }
            // SAFETY: Shared DirectWrite factory is thread-safe and standard for text layout.
            let dwrite_factory: IDWriteFactory =
                unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
                    .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
            // SAFETY: Creating one reusable solid-color brush on `d2d_context`.
            let brush = unsafe { d2d_context.CreateSolidColorBrush(&TEXT_WHITE, None) }
                .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;
            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            };
            // SAFETY: `stroke_props` is a valid stack descriptor for rounded caps and joins.
            let round_stroke: ID2D1StrokeStyle =
                unsafe { d2d_factory.CreateStrokeStyle(&raw const stroke_props, None) }
                    .map_err(|e| format!("CreateStrokeStyle failed: {e}"))?
                    .into();

            Ok(Self {
                d2d_factory,
                _d2d_device: d2d_device,
                d2d_context,
                dwrite_factory,
                brush,
                round_stroke,
                format_cache: HashMap::new(),
                icon_cache: HashMap::new(),
            })
        }

        pub(crate) fn context(&self) -> &ID2D1DeviceContext {
            &self.d2d_context
        }

        fn set_color(&self, color: D2D1_COLOR_F) {
            // SAFETY: `self.brush` is a valid D2D1 solid-color brush.
            unsafe { self.brush.SetColor(&raw const color) };
        }

        fn text_format(
            &mut self,
            font_size: f32,
            bold: bool,
            align_code: u8,
        ) -> Result<IDWriteTextFormat, String> {
            let clamped = font_size.clamp(8.0, 120.0);
            let key = ((clamped * 10.0).round() as u32, bold, align_code);
            if let Some(existing) = self.format_cache.get(&key) {
                return Ok(existing.clone());
            }
            let weight = if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            };
            // SAFETY: Static null-terminated UTF-16 family and locale strings outlive the call.
            let format = unsafe {
                self.dwrite_factory.CreateTextFormat(
                    PCWSTR(FONT_FAMILY_UTF16.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    clamped,
                    PCWSTR(LOCALE_JA_JP_UTF16.as_ptr()),
                )
            }
            .map_err(|e| format!("CreateTextFormat failed: {e}"))?;
            let text_align = match align_code {
                1 => DWRITE_TEXT_ALIGNMENT_CENTER,
                2 => DWRITE_TEXT_ALIGNMENT_TRAILING,
                _ => DWRITE_TEXT_ALIGNMENT_LEADING,
            };
            // SAFETY: `format` is freshly created; configuring alignment, single-line wrap, and
            // character ellipsis trimming.
            unsafe {
                let _ = format.SetTextAlignment(text_align);
                let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                if let Ok(ellipsis) = self.dwrite_factory.CreateEllipsisTrimmingSign(&format) {
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    let _ = format.SetTrimming(&raw const trimming, &ellipsis);
                }
            }
            self.format_cache.insert(key, format.clone());
            Ok(format)
        }

        fn create_layout(
            &mut self,
            text: &str,
            font_size: f32,
            bold: bool,
            align_code: u8,
            max_width: f32,
            max_height: f32,
        ) -> Result<(IDWriteTextLayout, DWRITE_TEXT_METRICS), String> {
            let format = self.text_format(font_size, bold, align_code)?;
            let wide: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: `wide` slice and `format` are valid for the duration of `CreateTextLayout`.
            let layout = unsafe {
                self.dwrite_factory.CreateTextLayout(
                    &wide,
                    &format,
                    max_width.max(1.0),
                    max_height.max(1.0),
                )
            }
            .map_err(|e| format!("CreateTextLayout failed: {e}"))?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            // SAFETY: `metrics` is a valid mutable local struct.
            unsafe { layout.GetMetrics(&raw mut metrics) }
                .map_err(|e| format!("GetMetrics failed: {e}"))?;
            Ok((layout, metrics))
        }

        fn draw_text_with_shadow(
            &self,
            layout: &IDWriteTextLayout,
            x: f32,
            y: f32,
            color: D2D1_COLOR_F,
            scale: f32,
        ) {
            let shadow_offset = (1.1 * scale).max(1.0);
            self.set_color(rgba(CONTRAST_RIM_RGB, 0.85));
            // SAFETY: `layout` and `self.brush` are valid on `self.d2d_context`.
            unsafe {
                self.d2d_context.DrawTextLayout(
                    Vector2::new(x, y + shadow_offset),
                    layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
            self.set_color(color);
            // SAFETY: `layout` and `self.brush` are valid on `self.d2d_context`.
            unsafe {
                self.d2d_context.DrawTextLayout(
                    Vector2::new(x, y),
                    layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                );
            }
        }

        fn icon_bitmap(&mut self, name: &str) -> Option<ID2D1Bitmap1> {
            if let Some(cached) = self.icon_cache.get(name) {
                return cached.clone();
            }
            let decoded = crate::icon(name)
                .and_then(|(bytes, _)| image::load_from_memory(bytes).ok())
                .map(|img| img.to_rgba8())
                .and_then(|rgba_img| {
                    let (width, height) = rgba_img.dimensions();
                    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
                    for px in rgba_img.pixels() {
                        let [r, g, b, a] = px.0;
                        let a16 = u16::from(a);
                        let rp = ((u16::from(r) * a16 + 127) / 255) as u8;
                        let gp = ((u16::from(g) * a16 + 127) / 255) as u8;
                        let bp = ((u16::from(b) * a16 + 127) / 255) as u8;
                        bgra.extend_from_slice(&[bp, gp, rp, a]);
                    }
                    let props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                        colorContext: ManuallyDrop::new(None),
                    };
                    // SAFETY: `bgra` holds `width * height * 4` bytes matching pitch and outlives call.
                    unsafe {
                        self.d2d_context.CreateBitmap(
                            D2D_SIZE_U { width, height },
                            Some(bgra.as_ptr().cast::<c_void>()),
                            width * 4,
                            &raw const props,
                        )
                    }
                    .ok()
                });
            self.icon_cache.insert(name.to_owned(), decoded.clone());
            decoded
        }

        /// Renders all `marks` onto the currently bound D2D1 render target between `BeginDraw`
        /// and `EndDraw`.
        pub(crate) fn render_marks(&mut self, vp: &Viewport, marks: &[Mark]) {
            for mark in marks {
                self.render_mark(vp, mark);
            }
            // SAFETY: Reset transform to identity after rendering marks.
            unsafe { self.d2d_context.SetTransform(&Matrix3x2::identity()) };
        }

        fn render_mark(&mut self, vp: &Viewport, mark: &Mark) {
            match mark {
                Mark::Frame {
                    area,
                    shape,
                    role,
                    rank,
                    tag,
                    anchor,
                } => {
                    self.draw_frame(
                        vp.area(*area, *anchor),
                        *shape,
                        *role,
                        *rank,
                        tag.as_deref(),
                        vp.scale,
                    );
                }
                Mark::Plate {
                    at,
                    height,
                    align,
                    role,
                    icon,
                    text,
                    anchor,
                } => {
                    let spec = PlateSpec {
                        pos: vp.point(*at, *anchor),
                        height: *height * vp.scale,
                        align: *align,
                        role: *role,
                        icon_name: icon.as_deref(),
                        text,
                    };
                    self.draw_plate(spec, vp.scale);
                }
                Mark::Arrow {
                    at,
                    size,
                    direction,
                    role,
                    label,
                    anchor,
                } => {
                    let spec = ArrowSpec {
                        pos: vp.point(*at, *anchor),
                        size: *size * vp.scale,
                        direction: *direction,
                        role: *role,
                        label: label.as_deref(),
                    };
                    self.draw_arrow(spec, vp);
                }
                Mark::Seek {
                    at,
                    direction,
                    role,
                    rank,
                    label,
                    detail,
                    anchor,
                } => {
                    let spec = SeekSpec {
                        pos: vp.point(*at, *anchor),
                        direction: *direction,
                        role: *role,
                        rank: *rank,
                        label,
                        detail: detail.as_deref(),
                    };
                    self.draw_seek(spec, vp);
                }
                Mark::ElephBadge {
                    at,
                    max_width,
                    star,
                    count,
                    count_unread,
                    done,
                    anchor,
                } => {
                    let spec = ElephBadgeSpec {
                        center: vp.point(*at, *anchor),
                        max_width: *max_width * vp.scale,
                        star: *star,
                        count,
                        count_unread: *count_unread,
                        done: *done,
                    };
                    self.draw_eleph_badge(spec, vp.scale);
                }
                Mark::List { .. }
                | Mark::StockTable { .. }
                | Mark::CountGrid { .. }
                | Mark::StudentGrid { .. } => {
                    self.render_panel_mark(vp, mark);
                }
            }
        }

        fn render_panel_mark(&mut self, vp: &Viewport, mark: &Mark) {
            match mark {
                Mark::List {
                    at,
                    width,
                    title,
                    role,
                    items,
                    anchor,
                } => {
                    let pos = vp.point(*at, *anchor);
                    self.draw_list(pos, *width * vp.scale, title, *role, items, vp.scale);
                }
                Mark::StockTable {
                    bottom_left,
                    width,
                    role,
                    tier_start,
                    rows,
                    anchor,
                } => {
                    let pos = vp.point(*bottom_left, *anchor);
                    self.draw_stock_table(
                        pos,
                        *width * vp.scale,
                        *role,
                        *tier_start,
                        rows,
                        vp.scale,
                    );
                }
                Mark::CountGrid {
                    bottom_right,
                    role,
                    group_size,
                    columns,
                    anchor,
                } => {
                    let pos = vp.point(*bottom_right, *anchor);
                    self.draw_count_grid(pos, *role, *group_size, columns, vp.scale);
                }
                Mark::StudentGrid {
                    bottom_left,
                    title,
                    overflow,
                    role,
                    columns,
                    tiles,
                    anchor,
                } => {
                    let spec = StudentGridSpec {
                        bottom_left: vp.point(*bottom_left, *anchor),
                        title,
                        overflow: overflow.as_deref(),
                        role: *role,
                        columns: *columns,
                        tiles,
                    };
                    self.draw_student_grid(spec, vp.scale);
                }
                Mark::Frame { .. }
                | Mark::Plate { .. }
                | Mark::Arrow { .. }
                | Mark::Seek { .. }
                | Mark::ElephBadge { .. } => {}
            }
        }

        fn draw_frame(
            &mut self,
            (x0, y0, x1, y1): (f32, f32, f32, f32),
            shape: Shape,
            role: Role,
            rank: Option<u8>,
            tag: Option<&str>,
            scale: f32,
        ) {
            let width = x1 - x0;
            let height = y1 - y0;
            if width <= 2.0 || height <= 2.0 {
                return;
            }
            let radius = (8.0 * scale).min(width * 0.25).min(height * 0.25);
            let rounded = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x0,
                    top: y0,
                    right: x1,
                    bottom: y1,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let cy = f32::midpoint(y0, y1);
            let transform = match shape {
                Shape::Slanted => skew_10_deg(cy),
                Shape::Rounded => Matrix3x2::identity(),
            };
            let rgb = role_rgb(role);

            // Multi-pass Tactical HUD stroke (transparent interior): outer glow, dark contrast
            // rim, saturated role core, and crisp white inner highlight.
            let passes = [
                (rgba(rgb, 0.16), 14.0 * scale),
                (rgba(rgb, 0.34), 8.5 * scale),
                (rgba(CONTRAST_RIM_RGB, 0.88), 5.6 * scale),
                (rgba(rgb, 0.98), 3.2 * scale),
                (rgba((1.0, 1.0, 1.0), 0.85), 1.1 * scale),
            ];
            // SAFETY: `self.d2d_context` and `self.brush` are valid inside `BeginDraw`.
            unsafe {
                self.d2d_context.SetTransform(&raw const transform);
                for (color, stroke_w) in passes {
                    self.brush.SetColor(&raw const color);
                    self.d2d_context.DrawRoundedRectangle(
                        &raw const rounded,
                        &self.brush,
                        stroke_w.max(1.0),
                        None,
                    );
                }
                self.d2d_context.SetTransform(&Matrix3x2::identity());
            }

            let badge_text = match (rank, tag) {
                (Some(r), Some(t)) if !t.is_empty() => Some(format!("#{r} {t}")),
                (Some(r), _) => Some(format!("#{r}")),
                (None, Some(t)) if !t.is_empty() => Some(t.to_owned()),
                _ => None,
            };
            if let Some(label) = badge_text {
                let overhang = match shape {
                    Shape::Slanted => (height * 0.5) * TAN_10_DEG,
                    Shape::Rounded => 0.0,
                };
                self.draw_rank_badge(
                    x0 + overhang + 2.0 * scale,
                    y0 - 10.0 * scale,
                    role,
                    &label,
                    scale,
                );
            }
        }

        fn draw_rank_badge(&mut self, x: f32, y: f32, role: Role, label: &str, scale: f32) {
            let h = (28.0 * scale).max(18.0);
            let font_size = (h * 0.56).max(10.0);
            let Ok((layout, metrics)) = self.create_layout(label, font_size, true, 1, 320.0, h)
            else {
                return;
            };
            let pad_x = (10.0 * scale).max(6.0);
            let w = (metrics.widthIncludingTrailingWhitespace + pad_x * 2.0).max(h * 1.15);
            let radius = (5.0 * scale).max(3.0);
            let rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let rgb = role_rgb(role);
            let skew = skew_10_deg(y + h * 0.5);
            // SAFETY: Drawing badge background and border on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&raw const skew);
                self.brush.SetColor(&rgba(rgb, 0.30));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const rect,
                    &self.brush,
                    (6.0 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(rgb, 0.96));
                self.d2d_context
                    .FillRoundedRectangle(&raw const rect, &self.brush);
                self.brush.SetColor(&rgba((1.0, 1.0, 1.0), 0.75));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const rect,
                    &self.brush,
                    (1.2 * scale).max(1.0),
                    None,
                );
                self.d2d_context.SetTransform(&Matrix3x2::identity());
            }

            // Re-layout centered inside the exact badge width so the text sits dead center.
            if let Ok((centered, _)) = self.create_layout(label, font_size, true, 1, w, h) {
                self.set_color(badge_ink(role));
                // SAFETY: `centered` layout and `self.brush` are valid on `self.d2d_context`.
                unsafe {
                    self.d2d_context.DrawTextLayout(
                        Vector2::new(x, y),
                        &centered,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    );
                }
            } else {
                self.draw_text_with_shadow(&layout, x + pad_x, y, TEXT_WHITE, scale);
            }
        }

        fn draw_plate(&mut self, spec: PlateSpec<'_>, scale: f32) {
            let PlateSpec {
                pos: (ax, ay),
                height,
                align,
                role,
                icon_name,
                text,
            } = spec;
            let h = height.max(18.0);
            let font_size = (h * 0.50).max(10.0);
            let icon = icon_name.and_then(|name| self.icon_bitmap(name));
            let icon_px = icon.as_ref().map(Self::bitmap_pixel_size);

            let Ok((text_layout, metrics)) =
                self.create_layout(text, font_size, true, 0, 1200.0, h)
            else {
                return;
            };
            let plate = compute_plate_layout(PlateMetrics {
                ax,
                ay,
                height,
                align,
                scale,
                text_w: metrics.widthIncludingTrailingWhitespace,
                icon_px,
            });
            let radius = (6.0 * scale).max(3.0);
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: plate.left,
                    top: plate.top,
                    right: plate.left + plate.width,
                    bottom: plate.top + plate.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let (al, at, ar, ab) = plate.accent_bar;
            let accent_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: al,
                    top: at,
                    right: ar,
                    bottom: ab,
                },
                radiusX: plate.accent_w * 0.4,
                radiusY: plate.accent_w * 0.4,
            };
            let rgb = role_rgb(role);
            let skew = skew_10_deg(ay);

            // SAFETY: Drawing slanted dark-glass plate, glow, accent bar, and rim on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&raw const skew);
                self.brush.SetColor(&rgba(rgb, 0.24));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (6.5 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.90));
                self.d2d_context
                    .FillRoundedRectangle(&raw const body, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.96));
                self.d2d_context
                    .FillRoundedRectangle(&raw const accent_rect, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.92));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (1.8 * scale).max(1.0),
                    None,
                );
                self.d2d_context.SetTransform(&Matrix3x2::identity());
            }

            if let (Some(bmp), Some(rect)) = (icon, plate.icon) {
                self.draw_bitmap_fit(&bmp, rect, 1.0);
            }
            self.draw_text_with_shadow(&text_layout, plate.text_x, plate.top, TEXT_WHITE, scale);
        }

        fn draw_list(
            &mut self,
            (x, y): (f32, f32),
            width: f32,
            title: &str,
            role: Role,
            items: &[ListItem],
            scale: f32,
        ) {
            let w = width.max(120.0);
            let header_h = (LIST_HEADER_H * scale).max(22.0);
            let row_h = (LIST_ROW_H * scale).max(20.0);
            let pad_bottom = (LIST_PAD_BOTTOM * scale).max(4.0);
            let total_h = header_h + (items.len() as f32) * row_h + pad_bottom;
            let radius = (8.0 * scale).max(4.0);
            let rgb = role_rgb(role);

            let panel = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + total_h,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let header_rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x + 1.0,
                    top: y + 1.0,
                    right: x + w - 1.0,
                    bottom: y + header_h,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let bar_w = (4.0 * scale).max(2.5);
            let header_bar = D2D_RECT_F {
                left: x + (6.0 * scale).max(4.0),
                top: y + (7.0 * scale).max(4.0),
                right: x + (6.0 * scale).max(4.0) + bar_w,
                bottom: y + header_h - (7.0 * scale).max(4.0),
            };

            // SAFETY: Drawing upright dark-glass list panel on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&Matrix3x2::identity());
                self.brush.SetColor(&rgba(rgb, 0.22));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (7.0 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.90));
                self.d2d_context
                    .FillRoundedRectangle(&raw const panel, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.16));
                self.d2d_context
                    .FillRoundedRectangle(&raw const header_rect, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.96));
                self.d2d_context
                    .FillRectangle(&raw const header_bar, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.35));
                self.d2d_context.DrawLine(
                    Vector2::new(x + 2.0, y + header_h),
                    Vector2::new(x + w - 2.0, y + header_h),
                    &self.brush,
                    (1.0 * scale).max(1.0),
                    None,
                );
                self.brush.SetColor(&rgba(rgb, 0.90));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (1.8 * scale).max(1.0),
                    None,
                );
            }

            let title_x = x + (14.0 * scale).max(10.0) + bar_w;
            let title_w = (w - (title_x - x) - 10.0 * scale).max(20.0);
            if let Ok((title_layout, _)) =
                self.create_layout(title, (15.5 * scale).max(11.0), true, 0, title_w, header_h)
            {
                self.draw_text_with_shadow(&title_layout, title_x, y, TEXT_WHITE, scale);
            }

            let (any_coin_icon, max_detail_w, measured_details) =
                self.measure_list_details(items, w, row_h, scale);

            for (idx, (item, row_detail_w)) in items.iter().zip(measured_details).enumerate() {
                let row_y = y + header_h + (idx as f32) * row_h;
                let detail_col_w = if any_coin_icon {
                    max_detail_w
                } else {
                    row_detail_w
                };
                self.draw_list_row(
                    ListRowDraw {
                        x,
                        y: row_y,
                        width: w,
                        row_h,
                        scale,
                        detail_col_w,
                    },
                    item,
                );
            }
        }

        fn measure_list_details(
            &mut self,
            items: &[ListItem],
            w: f32,
            row_h: f32,
            scale: f32,
        ) -> (bool, f32, Vec<f32>) {
            let font_size = (14.0 * scale).max(10.0);
            let max_detail_budget = (w * 0.42).max(24.0 * scale);
            let mut any_coin_icon = false;
            let mut max_detail_w = 0.0f32;
            let mut measured_details = Vec::with_capacity(items.len());

            for item in items {
                if item
                    .coin_icon
                    .as_deref()
                    .is_some_and(|name| self.icon_bitmap(name).is_some())
                {
                    any_coin_icon = true;
                }
                let detail_w = if let Some(detail) = item.detail.as_deref()
                    && !detail.is_empty()
                    && let Ok((_, metrics)) =
                        self.create_layout(detail, font_size, true, 2, max_detail_budget, row_h)
                {
                    (metrics.widthIncludingTrailingWhitespace + 4.0 * scale).min(max_detail_budget)
                } else {
                    0.0
                };
                max_detail_w = max_detail_w.max(detail_w);
                measured_details.push(detail_w);
            }
            (any_coin_icon, max_detail_w, measured_details)
        }

        fn apply_strikethrough(layout: &IDWriteTextLayout, text: &str) {
            let utf16_len = text.encode_utf16().count();
            if utf16_len == 0 {
                return;
            }
            let range = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: utf16_len as u32,
            };
            // SAFETY: `layout` is a valid DirectWrite text layout covering `utf16_len` UTF-16 code units.
            unsafe {
                let _ = layout.SetStrikethrough(true, range);
            }
        }

        fn bitmap_pixel_size(bmp: &ID2D1Bitmap1) -> (u32, u32) {
            // SAFETY: `bmp` is a valid D2D1 bitmap created on `self.d2d_context`.
            let px = unsafe { bmp.GetPixelSize() };
            (px.width, px.height)
        }

        fn draw_bitmap_fit(&self, bmp: &ID2D1Bitmap1, target: (f32, f32, f32, f32), opacity: f32) {
            let (bmp_w, bmp_h) = Self::bitmap_pixel_size(bmp);
            let (left, top, right, bottom) = fit_aspect_rect(target, bmp_w, bmp_h);
            if right <= left || bottom <= top {
                return;
            }
            let dst = D2D_RECT_F {
                left,
                top,
                right,
                bottom,
            };
            // SAFETY: `bmp` was created on `self.d2d_context` and `dst` is valid for this draw call.
            unsafe {
                self.d2d_context.DrawBitmap(
                    bmp,
                    Some(&raw const dst),
                    opacity,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
        }

        fn draw_list_row(&mut self, row: ListRowDraw, item: &ListItem) {
            let item_bmp = item.icon.as_deref().and_then(|name| self.icon_bitmap(name));
            let coin_bmp = item
                .coin_icon
                .as_deref()
                .and_then(|name| self.icon_bitmap(name));
            let has_detail = item.detail.as_deref().is_some_and(|d| !d.is_empty());

            let layout = compute_list_row_layout(ListRowMetrics {
                x: row.x,
                y: row.y,
                width: row.width,
                row_h: row.row_h,
                scale: row.scale,
                item_icon_px: item_bmp.as_ref().map(Self::bitmap_pixel_size),
                coin_icon_px: coin_bmp.as_ref().map(Self::bitmap_pixel_size),
                detail_col_w: row.detail_col_w,
                has_detail,
            });

            let item_rgb = role_rgb(item.role);
            let (bl, bt, br, bb) = layout.bar;
            let bar = D2D_RECT_F {
                left: bl,
                top: bt,
                right: br,
                bottom: bb,
            };
            self.set_color(rgba(item_rgb, 0.94));
            // SAFETY: Drawing row accent bar on active D2D1 context.
            unsafe {
                self.d2d_context.FillRectangle(&raw const bar, &self.brush);
            }

            if let (Some(bmp), Some(rect)) = (item_bmp, layout.item_icon) {
                let opacity = if item.done { 0.55 } else { 1.0 };
                self.draw_bitmap_fit(&bmp, rect, opacity);
            }

            if let (Some(bmp), Some(rect)) = (coin_bmp, layout.coin_icon) {
                let opacity = if item.done { 0.80 } else { 1.0 };
                self.draw_bitmap_fit(&bmp, rect, opacity);
            }

            let font_size = (14.0 * row.scale).max(10.0);
            if let (Some(detail), Some((detail_x, detail_w))) =
                (item.detail.as_deref(), layout.detail)
                && !detail.is_empty()
                && let Ok((detail_layout, _)) =
                    self.create_layout(detail, font_size, true, 2, detail_w, row.row_h)
            {
                self.draw_text_with_shadow(
                    &detail_layout,
                    detail_x,
                    row.y,
                    rgba(item_rgb, 0.98),
                    row.scale,
                );
            }

            if layout.label_w >= 8.0
                && let Ok((label_layout, _)) =
                    self.create_layout(&item.label, font_size, false, 0, layout.label_w, row.row_h)
            {
                let label_color = if item.done {
                    Self::apply_strikethrough(&label_layout, &item.label);
                    TEXT_MUTED
                } else {
                    TEXT_WHITE
                };
                self.draw_text_with_shadow(
                    &label_layout,
                    layout.label_x,
                    row.y,
                    label_color,
                    row.scale,
                );
            }
        }

        fn draw_stock_table(
            &mut self,
            (left, bottom): (f32, f32),
            width: f32,
            role: Role,
            tier_start: usize,
            rows: &[StockRow],
            scale: f32,
        ) {
            let col_count = rows.iter().map(|r| r.tiers.len()).max().unwrap_or(0);
            let Some(layout) = compute_stock_table_layout(StockTableMetrics {
                left,
                bottom,
                width,
                row_count: rows.len(),
                col_count,
                scale,
            }) else {
                return;
            };
            let radius = (6.0 * scale).max(3.0);
            let rgb = role_rgb(role);
            let panel = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: layout.left,
                    top: layout.top,
                    right: layout.left + layout.width,
                    bottom: layout.top + layout.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let (bl, bt, br, bb) = layout.accent_bar;
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: bl,
                    top: bt,
                    right: br,
                    bottom: bb,
                },
                radiusX: (br - bl) * 0.5,
                radiusY: (br - bl) * 0.5,
            };

            // SAFETY: Drawing upright dark-glass stock table panel on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&Matrix3x2::identity());
                self.brush.SetColor(&rgba(rgb, 0.18));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (5.0 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const panel, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const bar, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.72));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (1.3 * scale).max(1.0),
                    None,
                );
            }

            let font_size = (15.0 * scale).clamp(9.0, 48.0);
            let cell_radius = (3.0 * scale).max(1.5);
            for (row, row_layout) in rows.iter().zip(&layout.rows) {
                if let Some(icon_name) = row.icon.as_deref()
                    && let Some(bmp) = self.icon_bitmap(icon_name)
                {
                    self.draw_bitmap_fit(&bmp, row_layout.icon_box, 1.0);
                }
                for (tier_idx, (cell, cell_layout)) in
                    row.tiers.iter().zip(&row_layout.tiers).enumerate()
                {
                    let (cx0, cy0, cx1, cy1) = cell_layout.rect;
                    let cell_rect = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx0,
                            top: cy0,
                            right: cx1,
                            bottom: cy1,
                        },
                        radiusX: cell_radius,
                        radiusY: cell_radius,
                    };
                    self.set_color(rgba(
                        TIER_CELL_RGB[(tier_start + tier_idx).min(TIER_CELL_RGB.len() - 1)],
                        0.85,
                    ));
                    // SAFETY: Drawing rarity-tier cell fill on active D2D1 context.
                    unsafe {
                        self.d2d_context
                            .FillRoundedRectangle(&raw const cell_rect, &self.brush);
                    }
                    self.draw_stock_cell(
                        cell,
                        *cell_layout,
                        row_layout.top,
                        row_layout.height,
                        font_size,
                        scale,
                    );
                }
            }
        }

        fn draw_stock_cell(
            &mut self,
            cell: &StockCell,
            layout: super::StockTierCellLayout,
            row_top: f32,
            row_h: f32,
            font_size: f32,
            scale: f32,
        ) {
            match cell {
                StockCell::Empty => {}
                StockCell::Single(val) => {
                    self.draw_stock_value(val, layout.single, row_top, row_h, font_size, scale);
                }
                StockCell::Pair { left, right } => {
                    if let Some(val) = left {
                        self.draw_stock_value(
                            val,
                            layout.pair_left,
                            row_top,
                            row_h,
                            font_size,
                            scale,
                        );
                    }
                    let (sx, sw) = layout.pair_slash;
                    if let Ok((slash_layout, _)) =
                        self.create_layout("/", font_size * 0.88, false, 1, sw, row_h)
                    {
                        self.draw_text_with_shadow(
                            &slash_layout,
                            sx,
                            row_top,
                            STOCK_SLASH_COLOR,
                            scale,
                        );
                    }
                    if let Some(val) = right {
                        self.draw_stock_value(
                            val,
                            layout.pair_right,
                            row_top,
                            row_h,
                            font_size,
                            scale,
                        );
                    }
                }
            }
        }

        fn draw_stock_value(
            &mut self,
            val: &StockValue,
            (x, w): (f32, f32),
            row_top: f32,
            row_h: f32,
            font_size: f32,
            scale: f32,
        ) {
            let bold = !val.unread && val.role != Role::Neutral;
            if let Ok((text_layout, _)) =
                self.create_layout(&val.text, font_size, bold, 2, w, row_h)
            {
                self.draw_text_with_shadow(&text_layout, x, row_top, stock_value_color(val), scale);
            }
        }

        fn draw_count_grid(
            &mut self,
            (right, bottom): (f32, f32),
            role: Role,
            group_size: usize,
            columns: &[CountColumn],
            scale: f32,
        ) {
            let row_count = columns.iter().map(|c| c.entries.len()).max().unwrap_or(0);
            let has_header = columns.iter().any(|c| c.header.is_some());
            let Some(layout) = compute_count_grid_layout(CountGridMetrics {
                right,
                bottom,
                col_count: columns.len(),
                row_count,
                has_header,
                group_size,
                scale,
            }) else {
                return;
            };
            self.draw_count_grid_chrome(&layout, role, scale);
            self.draw_count_grid_contents(&layout, columns, scale);
        }

        fn draw_count_grid_chrome(&self, layout: &super::CountGridLayout, role: Role, scale: f32) {
            let radius = (6.0 * scale).max(3.0);
            let rgb = role_rgb(role);
            let panel = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: layout.left,
                    top: layout.top,
                    right: layout.left + layout.width,
                    bottom: layout.top + layout.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let (bl, bt, br, bb) = layout.accent_bar;
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: bl,
                    top: bt,
                    right: br,
                    bottom: bb,
                },
                radiusX: (br - bl) * 0.5,
                radiusY: (br - bl) * 0.5,
            };
            let rule_left = br + (4.0 * scale).max(2.0);
            let rule_right = layout.left + layout.width - (5.0 * scale).max(2.5);
            let rule_w = (1.0 * scale).max(1.0);

            // SAFETY: Drawing upright dark-glass count grid panel and dividers on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&Matrix3x2::identity());
                self.brush.SetColor(&rgba(rgb, 0.18));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (5.0 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const panel, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const bar, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.72));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (1.3 * scale).max(1.0),
                    None,
                );
                if let Some(hy) = layout.header_rule_y {
                    self.brush.SetColor(&rgba(rgb, 0.34));
                    self.d2d_context.DrawLine(
                        Vector2::new(rule_left, hy),
                        Vector2::new(rule_right, hy),
                        &self.brush,
                        rule_w,
                        None,
                    );
                }
                self.brush.SetColor(&rgba((1.0, 1.0, 1.0), 0.14));
                for &gy in &layout.group_dividers_y {
                    self.d2d_context.DrawLine(
                        Vector2::new(rule_left, gy),
                        Vector2::new(rule_right, gy),
                        &self.brush,
                        rule_w,
                        None,
                    );
                }
                for &dx in &layout.col_dividers_x {
                    self.d2d_context.DrawLine(
                        Vector2::new(dx, bt),
                        Vector2::new(dx, bb),
                        &self.brush,
                        rule_w,
                        None,
                    );
                }
            }
        }

        fn draw_count_grid_contents(
            &mut self,
            layout: &super::CountGridLayout,
            columns: &[CountColumn],
            scale: f32,
        ) {
            if let Some((hy, hh)) = layout.header_y {
                let header_font = (12.5 * scale).clamp(8.5, 36.0);
                for (col, &(cx, cw)) in columns.iter().zip(&layout.col_headers) {
                    if let Some(header) = col.header.as_deref()
                        && !header.is_empty()
                        && let Ok((hl, _)) =
                            self.create_layout(header, header_font, true, 1, cw, hh)
                    {
                        self.draw_text_with_shadow(&hl, cx, hy, TEXT_WHITE, scale);
                    }
                }
            }

            let font_size = (15.0 * scale).clamp(9.0, 48.0);
            let tile_radius = (3.5 * scale).max(1.5);
            let tile_inset = (1.5 * scale).max(1.0);
            for (col, col_cells) in columns.iter().zip(&layout.cells) {
                for (entry_opt, cell) in col.entries.iter().zip(col_cells) {
                    let Some(entry) = entry_opt else {
                        continue;
                    };
                    if let Some(icon_name) = entry.icon.as_deref()
                        && let Some(bmp) = self.icon_bitmap(icon_name)
                    {
                        let (ix0, iy0, ix1, iy1) = cell.icon_box;
                        let tile = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: ix0,
                                top: iy0,
                                right: ix1,
                                bottom: iy1,
                            },
                            radiusX: tile_radius,
                            radiusY: tile_radius,
                        };
                        self.set_color(rgba((0.88, 0.94, 1.0), 0.22));
                        // SAFETY: Drawing soft light icon backing tile on active D2D1 context.
                        unsafe {
                            self.d2d_context
                                .FillRoundedRectangle(&raw const tile, &self.brush);
                        }
                        self.draw_bitmap_fit(
                            &bmp,
                            (
                                ix0 + tile_inset,
                                iy0 + tile_inset,
                                ix1 - tile_inset,
                                iy1 - tile_inset,
                            ),
                            1.0,
                        );
                    }
                    self.draw_stock_value(
                        &entry.value,
                        (cell.text_x, cell.text_w),
                        cell.row_top,
                        cell.row_h,
                        font_size,
                        scale,
                    );
                }
            }
        }

        fn draw_student_grid(&mut self, spec: StudentGridSpec<'_>, scale: f32) {
            let overflow = spec.overflow.filter(|s| !s.is_empty());
            let has_header = !spec.title.is_empty() || overflow.is_some();
            let Some(layout) = compute_student_grid_layout(StudentGridMetrics {
                left: spec.bottom_left.0,
                bottom: spec.bottom_left.1,
                col_count: spec.columns,
                tile_count: spec.tiles.len(),
                has_header,
                scale,
            }) else {
                return;
            };
            self.draw_student_grid_chrome(&layout, spec.title, overflow, spec.role, scale);
            self.draw_student_grid_tiles(&layout, spec.tiles, scale);
        }

        fn draw_student_grid_chrome(
            &mut self,
            layout: &super::StudentGridLayout,
            title: &str,
            overflow: Option<&str>,
            role: Role,
            scale: f32,
        ) {
            let radius = (6.0 * scale).max(3.0);
            let rgb = role_rgb(role);
            let panel = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: layout.left,
                    top: layout.top,
                    right: layout.left + layout.width,
                    bottom: layout.top + layout.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let (bl, bt, br, bb) = layout.accent_bar;
            let bar = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: bl,
                    top: bt,
                    right: br,
                    bottom: bb,
                },
                radiusX: (br - bl) * 0.5,
                radiusY: (br - bl) * 0.5,
            };

            // SAFETY: Drawing upright dark-glass student grid panel on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&Matrix3x2::identity());
                self.brush.SetColor(&rgba(rgb, 0.18));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (5.0 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const panel, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const bar, &self.brush);
                self.brush.SetColor(&rgba(rgb, 0.72));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const panel,
                    &self.brush,
                    (1.3 * scale).max(1.0),
                    None,
                );
                if let Some(hy) = layout.header_rule_y {
                    let rule_left = br + (4.0 * scale).max(2.0);
                    let rule_right = layout.left + layout.width - (5.0 * scale).max(2.5);
                    self.brush.SetColor(&rgba(rgb, 0.34));
                    self.d2d_context.DrawLine(
                        Vector2::new(rule_left, hy),
                        Vector2::new(rule_right, hy),
                        &self.brush,
                        (1.0 * scale).max(1.0),
                        None,
                    );
                }
            }

            if let Some((hx, hy, hw, hh)) = layout.header {
                let header_font = (12.5 * scale).clamp(8.5, 36.0);
                let header_gap = (4.0 * scale).max(2.0);
                let overflow_w = if overflow.is_some() {
                    (hw * 0.42).min(110.0 * scale)
                } else {
                    0.0
                };
                if !title.is_empty() {
                    let title_w = if overflow.is_some() {
                        (hw - overflow_w - header_gap).max(16.0)
                    } else {
                        hw
                    };
                    if let Ok((tl, _)) =
                        self.create_layout(title, header_font, true, 0, title_w, hh)
                    {
                        self.draw_text_with_shadow(&tl, hx, hy, TEXT_WHITE, scale);
                    }
                }
                if let Some(ov) = overflow
                    && let Ok((ol, _)) =
                        self.create_layout(ov, header_font, true, 2, overflow_w.max(16.0), hh)
                {
                    let ox = if title.is_empty() {
                        hx
                    } else {
                        hx + hw - overflow_w.max(16.0)
                    };
                    self.draw_text_with_shadow(
                        &ol,
                        ox,
                        hy,
                        rgba(role_rgb(Role::Warn), 0.98),
                        scale,
                    );
                }
            }
        }

        fn draw_student_grid_tiles(
            &mut self,
            layout: &super::StudentGridLayout,
            tiles: &[StudentTile],
            scale: f32,
        ) {
            let tile_radius = (4.5 * scale).max(2.0);
            let tile_stroke = (1.0 * scale).max(0.8);
            let count_font = (14.5 * scale).clamp(9.0, 44.0);
            let good_rgb = role_rgb(Role::Good);

            for (tile, slot) in tiles.iter().zip(&layout.tiles) {
                let (x0, y0, x1, y1) = slot.rect;
                let card = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x0,
                        top: y0,
                        right: x1,
                        bottom: y1,
                    },
                    radiusX: tile_radius,
                    radiusY: tile_radius,
                };
                let (fill, border) = if tile.done {
                    (rgba(good_rgb, 0.13), rgba(good_rgb, 0.56))
                } else {
                    (rgba((0.88, 0.94, 1.0), 0.08), rgba((0.88, 0.94, 1.0), 0.18))
                };
                // SAFETY: Drawing student tile backing card on active D2D1 context.
                unsafe {
                    self.brush.SetColor(&raw const fill);
                    self.d2d_context
                        .FillRoundedRectangle(&raw const card, &self.brush);
                    self.brush.SetColor(&raw const border);
                    self.d2d_context.DrawRoundedRectangle(
                        &raw const card,
                        &self.brush,
                        tile_stroke,
                        None,
                    );
                }

                if let Some(icon_name) = tile.icon.as_deref()
                    && let Some(bmp) = self.icon_bitmap(icon_name)
                {
                    let opacity = if tile.done { 0.62 } else { 1.0 };
                    self.draw_bitmap_fit(&bmp, slot.icon_box, opacity);
                } else if !tile.fallback_label.is_empty() {
                    let (ix0, iy0, ix1, iy1) = slot.icon_box;
                    let fallback_font = (11.5 * scale).clamp(8.5, 28.0);
                    let fallback_color = if tile.done { TEXT_MUTED } else { TEXT_WHITE };
                    if let Ok((fl, _)) = self.create_layout(
                        &tile.fallback_label,
                        fallback_font,
                        true,
                        1,
                        (ix1 - ix0).max(8.0),
                        (iy1 - iy0).max(10.0),
                    ) {
                        self.draw_text_with_shadow(&fl, ix0, iy0, fallback_color, scale);
                    }
                }

                self.draw_star_badge(slot.star_center, slot.star_size, tile.star, scale);

                let (cx0, cy0, cx1, cy1) = slot.count_rect;
                let count_color = if tile.count_unread {
                    STOCK_UNREAD_COLOR
                } else if tile.done {
                    stock_role_color(Role::Good)
                } else {
                    TEXT_WHITE
                };
                if let Ok((cl, _)) = self.create_layout(
                    &tile.count,
                    count_font,
                    !tile.count_unread,
                    2,
                    (cx1 - cx0).max(8.0),
                    (cy1 - cy0).max(10.0),
                ) {
                    self.draw_text_with_shadow(&cl, cx0, cy0, count_color, scale);
                }
            }
        }

        fn create_star_geometry(
            &self,
            cx: f32,
            cy: f32,
            outer_r: f32,
            inner_r: f32,
        ) -> Result<ID2D1PathGeometry1, String> {
            use std::f32::consts::FRAC_PI_2;
            use std::f32::consts::PI;

            let mut pts = [Vector2::new(0.0, 0.0); 10];
            for (i, pt) in pts.iter_mut().enumerate() {
                let angle = -FRAC_PI_2 + (i as f32) * (PI / 5.0);
                let r = if i % 2 == 0 { outer_r } else { inner_r };
                *pt = Vector2::new(cx + r * angle.cos(), cy + r * angle.sin());
            }
            // SAFETY: Creating a local D2D1 path geometry and populating its closed 10-vertex star.
            unsafe {
                let geom = self
                    .d2d_factory
                    .CreatePathGeometry()
                    .map_err(|e| format!("CreatePathGeometry failed: {e}"))?;
                let sink = geom
                    .Open()
                    .map_err(|e| format!("ID2D1PathGeometry::Open failed: {e}"))?;
                sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&pts[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()
                    .map_err(|e| format!("ID2D1GeometrySink::Close failed: {e}"))?;
                Ok(geom)
            }
        }

        fn draw_star_badge(
            &mut self,
            (cx, cy): (f32, f32),
            size: f32,
            badge: StarBadge,
            scale: f32,
        ) {
            let outer_r = (size * 0.50).max(5.0);
            let inner_r = outer_r * 0.54;
            let (fill, rim, ink, text) = match badge {
                StarBadge::Student(n) => (
                    rgba((1.0, 212.0 / 255.0, 58.0 / 255.0), 0.98),
                    rgba((232.0 / 255.0, 137.0 / 255.0, 12.0 / 255.0), 0.98),
                    rgba(CONTRAST_RIM_RGB, 0.98),
                    n.to_string(),
                ),
                StarBadge::Weapon(n) => (
                    rgba((100.0 / 255.0, 228.0 / 255.0, 1.0), 0.98),
                    rgba((36.0 / 255.0, 132.0 / 255.0, 174.0 / 255.0), 0.98),
                    rgba(CONTRAST_RIM_RGB, 0.98),
                    n.to_string(),
                ),
                StarBadge::Unknown => (
                    rgba((88.0 / 255.0, 100.0 / 255.0, 118.0 / 255.0), 0.94),
                    rgba((58.0 / 255.0, 68.0 / 255.0, 84.0 / 255.0), 0.94),
                    TEXT_WHITE,
                    "?".to_owned(),
                ),
            };
            if let Ok(geom) = self.create_star_geometry(cx, cy, outer_r, inner_r) {
                // SAFETY: Drawing 5-pointed star polygon with dark contrast halo and colored rim.
                unsafe {
                    self.d2d_context.SetTransform(&Matrix3x2::identity());
                    self.brush.SetColor(&rgba(CONTRAST_RIM_RGB, 0.72));
                    self.d2d_context.DrawGeometry(
                        &geom,
                        &self.brush,
                        (2.8 * scale).max(1.5),
                        Some(&self.round_stroke),
                    );
                    self.brush.SetColor(&raw const fill);
                    self.d2d_context.FillGeometry(&geom, &self.brush, None);
                    self.brush.SetColor(&raw const rim);
                    self.d2d_context.DrawGeometry(
                        &geom,
                        &self.brush,
                        (1.4 * scale).max(0.9),
                        Some(&self.round_stroke),
                    );
                }
            }

            let digit_box = outer_r * 1.45;
            let font_size = (size * 0.54).clamp(8.5, 28.0);
            if let Ok((layout, _)) =
                self.create_layout(&text, font_size, true, 1, digit_box, digit_box)
            {
                self.set_color(ink);
                // SAFETY: Drawing centered digit directly inside the star's visual body.
                unsafe {
                    self.d2d_context.DrawTextLayout(
                        Vector2::new(cx - digit_box * 0.5, cy - digit_box * 0.5 - 0.6 * scale),
                        &layout,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    );
                }
            }
        }

        fn draw_eleph_badge(&mut self, spec: ElephBadgeSpec<'_>, scale: f32) {
            let font_size = (15.0 * scale).clamp(9.5, 36.0);
            let measure_h = (ELEPH_BADGE_HEIGHT * scale).max(16.0);
            // Add 2 px ceiling slack so DirectWrite trimming never turns short counts into "...".
            let text_w = self
                .create_layout(
                    spec.count,
                    font_size,
                    !spec.count_unread,
                    0,
                    spec.max_width.max(32.0),
                    measure_h,
                )
                .map_or(font_size * 2.0, |(_, m)| {
                    m.width.max(m.widthIncludingTrailingWhitespace).ceil() + 2.0
                });
            let Some(layout) = compute_eleph_badge_layout(ElephBadgeMetrics {
                cx: spec.center.0,
                cy: spec.center.1,
                max_width: spec.max_width,
                text_w,
                scale,
            }) else {
                return;
            };

            let radius = (layout.height * 0.36).clamp(4.0, 12.0);
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: layout.left,
                    top: layout.top,
                    right: layout.left + layout.width,
                    bottom: layout.top + layout.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let border_rgb = if spec.done {
                role_rgb(Role::Good)
            } else {
                role_rgb(Role::Recommend)
            };
            // SAFETY: Drawing compact dark-glass pill backing on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&Matrix3x2::identity());
                self.brush.SetColor(&rgba(CONTRAST_RIM_RGB, 0.72));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const pill,
                    &self.brush,
                    (3.4 * scale).max(2.0),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.90));
                self.d2d_context
                    .FillRoundedRectangle(&raw const pill, &self.brush);
                self.brush.SetColor(&rgba(border_rgb, 0.72));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const pill,
                    &self.brush,
                    (1.3 * scale).max(1.0),
                    None,
                );
            }

            self.draw_star_badge(layout.star_center, layout.star_size, spec.star, scale);

            let (cx0, cy0, cx1, cy1) = layout.count_rect;
            let count_color = if spec.count_unread {
                STOCK_UNREAD_COLOR
            } else if spec.done {
                stock_role_color(Role::Good)
            } else {
                TEXT_WHITE
            };
            if let Ok((cl, _)) = self.create_layout(
                spec.count,
                font_size,
                !spec.count_unread,
                0,
                (cx1 - cx0).max(8.0),
                (cy1 - cy0).max(10.0),
            ) {
                self.draw_text_with_shadow(&cl, cx0, cy0, count_color, scale);
            }
        }

        fn create_chevron_geometry(
            &self,
            cx: f32,
            cy: f32,
            size: f32,
            direction: Direction,
        ) -> Result<ID2D1PathGeometry1, String> {
            // Canonical right-pointing chevron in [-0.5, 0.5] normalized box, then rotated.
            let raw_pts: [(f32, f32); 6] = [
                (-0.32, -0.46),
                (0.04, -0.46),
                (0.46, 0.0),
                (0.04, 0.46),
                (-0.32, 0.46),
                (0.10, 0.0),
            ];
            let rot = |(px, py): (f32, f32)| -> Vector2 {
                let (rx, ry) = match direction {
                    Direction::Right => (px, py),
                    Direction::Left => (-px, py),
                    Direction::Down => (-py, px),
                    Direction::Up => (py, -px),
                };
                Vector2::new(cx + rx * size, cy + ry * size)
            };
            // SAFETY: Creating a local D2D1 path geometry and populating its closed polygon sink.
            unsafe {
                let geom = self
                    .d2d_factory
                    .CreatePathGeometry()
                    .map_err(|e| format!("CreatePathGeometry failed: {e}"))?;
                let sink = geom
                    .Open()
                    .map_err(|e| format!("ID2D1PathGeometry::Open failed: {e}"))?;
                sink.BeginFigure(rot(raw_pts[0]), D2D1_FIGURE_BEGIN_FILLED);
                let tail: [Vector2; 5] = [
                    rot(raw_pts[1]),
                    rot(raw_pts[2]),
                    rot(raw_pts[3]),
                    rot(raw_pts[4]),
                    rot(raw_pts[5]),
                ];
                sink.AddLines(&tail);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()
                    .map_err(|e| format!("ID2D1GeometrySink::Close failed: {e}"))?;
                Ok(geom)
            }
        }

        fn draw_arrow(&mut self, spec: ArrowSpec<'_>, vp: &Viewport) {
            let ArrowSpec {
                pos: (cx, cy),
                size,
                direction,
                role,
                label,
            } = spec;
            let scale = vp.scale;
            let sz = size.max(20.0);
            let rgb = role_rgb(role);
            if let Ok(geom) = self.create_chevron_geometry(cx, cy, sz, direction) {
                // SAFETY: Drawing layered tactical chevron geometry on active D2D1 context.
                unsafe {
                    self.d2d_context.SetTransform(&Matrix3x2::identity());
                    self.brush.SetColor(&rgba(rgb, 0.25));
                    self.d2d_context.DrawGeometry(
                        &geom,
                        &self.brush,
                        (10.0 * scale).max(3.0),
                        None,
                    );
                    self.brush.SetColor(&rgba(CONTRAST_RIM_RGB, 0.88));
                    self.d2d_context
                        .DrawGeometry(&geom, &self.brush, (4.5 * scale).max(2.0), None);
                    self.brush.SetColor(&rgba(rgb, 0.96));
                    self.d2d_context.FillGeometry(&geom, &self.brush, None);
                    self.brush.SetColor(&rgba((1.0, 1.0, 1.0), 0.85));
                    self.d2d_context
                        .DrawGeometry(&geom, &self.brush, (1.4 * scale).max(1.0), None);
                }
            }

            if let Some(text) = label
                && !text.is_empty()
            {
                let plate_h = (32.0 * scale).max(20.0);
                let edge_margin = (10.0 * scale).max(4.0);
                let (px, py, align) = match direction {
                    Direction::Left => (
                        (cx - sz * 0.65).max(edge_margin),
                        cy + sz * 0.56 + plate_h * 0.5,
                        Align::Left,
                    ),
                    Direction::Right => (
                        (cx + sz * 0.65).min(vp.width as f32 - edge_margin),
                        cy + sz * 0.56 + plate_h * 0.5,
                        Align::Right,
                    ),
                    Direction::Up => (cx, cy + sz * 0.56 + plate_h * 0.5, Align::Center),
                    Direction::Down => (cx, cy - sz * 0.56 - plate_h * 0.5, Align::Center),
                };
                self.draw_plate(
                    PlateSpec {
                        pos: (px, py),
                        height: plate_h,
                        align,
                        role,
                        icon_name: None,
                        text,
                    },
                    scale,
                );
            }
        }

        fn create_open_chevron(
            &self,
            cx: f32,
            cy: f32,
            half_w: f32,
            drop: f32,
            dir: f32,
        ) -> Result<ID2D1PathGeometry1, String> {
            let wing_y = cy - drop * dir;
            let tip_y = cy + drop * 0.45 * dir;
            // SAFETY: Creating a local D2D1 path geometry and populating an open two-segment V.
            unsafe {
                let geom = self
                    .d2d_factory
                    .CreatePathGeometry()
                    .map_err(|e| format!("CreatePathGeometry failed: {e}"))?;
                let sink = geom
                    .Open()
                    .map_err(|e| format!("ID2D1PathGeometry::Open failed: {e}"))?;
                sink.BeginFigure(Vector2::new(cx - half_w, wing_y), D2D1_FIGURE_BEGIN_HOLLOW);
                sink.AddLine(Vector2::new(cx, tip_y));
                sink.AddLine(Vector2::new(cx + half_w, wing_y));
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()
                    .map_err(|e| format!("ID2D1GeometrySink::Close failed: {e}"))?;
                Ok(geom)
            }
        }

        fn draw_seek_chevrons(&self, layout: super::SeekLayout, rgb: (f32, f32, f32), scale: f32) {
            // Primary bold chevron with soft outer glow, dark contrast rim, role core, and white highlight.
            if let Ok(primary) = self.create_open_chevron(
                layout.chevron_cx,
                layout.primary_chevron_y,
                layout.chevron_half_w,
                layout.chevron_drop,
                layout.chevron_dir,
            ) {
                let passes = [
                    (rgba(rgb, 0.30), (9.0 * scale).max(3.0)),
                    (rgba(CONTRAST_RIM_RGB, 0.78), (5.0 * scale).max(2.0)),
                    (rgba(rgb, 0.98), (3.2 * scale).max(1.6)),
                    (rgba((1.0, 1.0, 1.0), 0.78), (1.1 * scale).max(0.8)),
                ];
                // SAFETY: Drawing layered rounded chevron path on active D2D1 context.
                unsafe {
                    self.d2d_context.SetTransform(&Matrix3x2::identity());
                    for (color, width) in passes {
                        self.brush.SetColor(&raw const color);
                        self.d2d_context.DrawGeometry(
                            &primary,
                            &self.brush,
                            width,
                            &self.round_stroke,
                        );
                    }
                }
            }

            // Secondary slightly smaller chevron offset further in the scroll direction (Rio DNA).
            if let Ok(secondary) = self.create_open_chevron(
                layout.chevron_cx,
                layout.secondary_chevron_y,
                layout.chevron_half_w * 0.68,
                layout.chevron_drop * 0.68,
                layout.chevron_dir,
            ) {
                let passes = [
                    (rgba(rgb, 0.22), (6.0 * scale).max(2.0)),
                    (rgba(rgb, 0.74), (2.4 * scale).max(1.2)),
                ];
                // SAFETY: Drawing secondary rounded chevron path on active D2D1 context.
                unsafe {
                    self.d2d_context.SetTransform(&Matrix3x2::identity());
                    for (color, width) in passes {
                        self.brush.SetColor(&raw const color);
                        self.d2d_context.DrawGeometry(
                            &secondary,
                            &self.brush,
                            width,
                            &self.round_stroke,
                        );
                    }
                }
            }
        }

        fn draw_seek_panel_body(
            &self,
            layout: super::SeekLayout,
            rgb: (f32, f32, f32),
            scale: f32,
        ) {
            let radius = (8.0 * scale).max(4.0);
            let body = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: layout.left,
                    top: layout.top,
                    right: layout.left + layout.width,
                    bottom: layout.top + layout.height,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let skew = skew_10_deg(layout.top + layout.height * 0.5);
            // SAFETY: Drawing slanted dark-glass seek panel with Tactical HUD outer glow and rim.
            unsafe {
                self.d2d_context.SetTransform(&raw const skew);
                self.brush.SetColor(&rgba(rgb, 0.16));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (12.0 * scale).max(3.5),
                    None,
                );
                self.brush.SetColor(&rgba(rgb, 0.34));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (7.0 * scale).max(2.5),
                    None,
                );
                self.brush.SetColor(&rgba(DARK_GLASS_RGB, 0.92));
                self.d2d_context
                    .FillRoundedRectangle(&raw const body, &self.brush);
                self.brush.SetColor(&rgba(CONTRAST_RIM_RGB, 0.86));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (4.4 * scale).max(1.8),
                    None,
                );
                self.brush.SetColor(&rgba(rgb, 0.96));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (2.4 * scale).max(1.2),
                    None,
                );
                self.brush.SetColor(&rgba((1.0, 1.0, 1.0), 0.55));
                self.d2d_context.DrawRoundedRectangle(
                    &raw const body,
                    &self.brush,
                    (0.9 * scale).max(0.7),
                    None,
                );
                self.d2d_context.SetTransform(&Matrix3x2::identity());
            }
        }

        fn draw_seek_pill(&mut self, pill: SeekPillSpec<'_>, scale: f32) {
            let (x0, y0, x1, y1) = pill.rect;
            let h = (y1 - y0).max(1.0);
            let w = (x1 - x0).max(1.0);
            let radius = (5.0 * scale).max(2.5);
            let rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x0,
                    top: y0,
                    right: x1,
                    bottom: y1,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let skew = skew_10_deg(f32::midpoint(y0, y1));
            // SAFETY: Drawing slanted inner pill on active D2D1 context.
            unsafe {
                self.d2d_context.SetTransform(&raw const skew);
                self.brush.SetColor(&raw const pill.fill);
                self.d2d_context
                    .FillRoundedRectangle(&raw const rect, &self.brush);
                self.brush.SetColor(&raw const pill.border);
                self.d2d_context.DrawRoundedRectangle(
                    &raw const rect,
                    &self.brush,
                    (1.4 * scale).max(1.0),
                    None,
                );
                self.d2d_context.SetTransform(&Matrix3x2::identity());
            }
            if let Ok((centered, _)) = self.create_layout(pill.text, pill.font_size, true, 1, w, h)
            {
                self.set_color(pill.ink);
                // SAFETY: `centered` layout and `self.brush` are valid on `self.d2d_context`.
                unsafe {
                    self.d2d_context.DrawTextLayout(
                        Vector2::new(x0, y0),
                        &centered,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    );
                }
            }
        }

        fn draw_seek(&mut self, spec: SeekSpec<'_>, vp: &Viewport) {
            let scale = vp.scale;
            let row_h = (30.0 * scale).max(20.0);
            let rank_font = (16.0 * scale).max(10.5);
            let label_font = (24.0 * scale).max(13.0);
            let detail_font = (15.0 * scale).max(10.0);

            let rank_str = spec.rank.map(|r| format!("#{r}"));
            let rank_text_w = rank_str.as_deref().and_then(|s| {
                self.create_layout(s, rank_font, true, 1, 200.0, row_h)
                    .ok()
                    .map(|(_, m)| m.widthIncludingTrailingWhitespace)
            });
            let Ok((label_layout, label_metrics)) =
                self.create_layout(spec.label, label_font, true, 0, 480.0, row_h)
            else {
                return;
            };
            let detail_text = spec.detail.filter(|d| !d.is_empty());
            let detail_text_w = detail_text.and_then(|s| {
                self.create_layout(s, detail_font, true, 1, 240.0, row_h)
                    .ok()
                    .map(|(_, m)| m.widthIncludingTrailingWhitespace)
            });

            let layout = compute_seek_layout(SeekMetrics {
                cx: spec.pos.0,
                cy: spec.pos.1,
                direction: spec.direction,
                scale,
                vp_width: vp.width as f32,
                vp_height: vp.height as f32,
                rank_text_w,
                label_text_w: label_metrics.widthIncludingTrailingWhitespace,
                detail_text_w,
            });
            let rgb = role_rgb(spec.role);

            self.draw_seek_panel_body(layout, rgb, scale);
            self.draw_seek_chevrons(layout, rgb, scale);

            if let (Some(text), Some(rect)) = (rank_str.as_deref(), layout.rank_pill) {
                self.draw_seek_pill(
                    SeekPillSpec {
                        rect,
                        text,
                        font_size: rank_font,
                        fill: rgba(rgb, 0.96),
                        border: rgba((1.0, 1.0, 1.0), 0.72),
                        ink: badge_ink(spec.role),
                    },
                    scale,
                );
            }

            self.draw_text_with_shadow(
                &label_layout,
                layout.label_x,
                layout.row_top,
                TEXT_WHITE,
                scale,
            );

            if let (Some(text), Some(rect)) = (detail_text, layout.detail_pill) {
                self.draw_seek_pill(
                    SeekPillSpec {
                        rect,
                        text,
                        font_size: detail_font,
                        fill: rgba((20.0 / 255.0, 26.0 / 255.0, 46.0 / 255.0), 0.96),
                        border: rgba(rgb, 0.92),
                        ink: TEXT_WHITE,
                    },
                    scale,
                );
            }
        }
    }

    /// Extended Win32 window styles for the click-through topmost `DirectComposition` overlay.
    ///
    /// Pairs `WS_EX_LAYERED | WS_EX_TRANSPARENT` so Windows routes mouse clicks, drags, and wheel
    /// input through to underlying processes (`BlueArchive.exe`), while `WS_EX_NOREDIRECTIONBITMAP`
    /// prevents GDI redirection surface allocation so `DirectComposition` composites directly.
    pub(crate) const fn overlay_ex_style() -> u32 {
        WS_EX_TOPMOST
            | WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_NOREDIRECTIONBITMAP
    }

    /// Click-through topmost transparent overlay window created with
    /// `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP` (cross-process
    /// click-through with zero GDI redirection surface).
    pub(crate) struct OverlayWindow {
        hwnd: SYS_HWND,
        visible: bool,
        placement: Option<OverlayPlacement>,
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: SYS_HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            // SAFETY: Forwarding unhandled messages to Windows' default window procedure.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn ensure_window_class() -> Result<(), String> {
        static CLASS_REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
        CLASS_REGISTERED
            .get_or_init(|| {
                // SAFETY: `GetModuleHandleW(null)` returns the current executable module handle.
                let hinstance = unsafe { GetModuleHandleW(null()) };
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(overlay_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: WINDOW_CLASS_UTF16.as_ptr(),
                    hIconSm: null_mut(),
                };
                // SAFETY: `wc` is fully initialized with static class name and valid WndProc.
                let atom = unsafe { RegisterClassExW(&raw const wc) };
                if atom == 0 {
                    let err = std::io::Error::last_os_error();
                    // ERROR_CLASS_ALREADY_EXISTS (1410) is benign across tests in the same process.
                    if err.raw_os_error() != Some(1410) {
                        return Err(format!("RegisterClassExW failed: {err}"));
                    }
                }
                Ok(())
            })
            .clone()
    }

    impl OverlayWindow {
        pub(crate) fn create() -> Result<Self, String> {
            ensure_window_class()?;
            // SAFETY: Per-monitor DPI awareness ensures physical-pixel coordinates match WGC.
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            // SAFETY: `GetModuleHandleW(null)` returns the current module handle.
            let hinstance = unsafe { GetModuleHandleW(null()) };
            let ex_style = overlay_ex_style();
            // SAFETY: Creating a click-through popup DirectComposition host window without GDI
            // redirection.
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    WINDOW_CLASS_UTF16.as_ptr(),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    null(),
                )
            };
            if hwnd.is_null() {
                return Err(format!(
                    "CreateWindowExW failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self {
                hwnd,
                visible: false,
                placement: None,
            })
        }

        pub(crate) fn hwnd(&self) -> HWND {
            HWND(self.hwnd)
        }

        pub(crate) fn is_visible(&self) -> bool {
            self.visible
        }

        pub(crate) fn show_at(&mut self, placement: OverlayPlacement) {
            let needs_pos = !self.visible || self.placement != Some(placement);
            if needs_pos {
                // SAFETY: `self.hwnd` is a live window owned by this thread.
                unsafe {
                    SetWindowPos(
                        self.hwnd,
                        HWND_TOPMOST,
                        placement.x,
                        placement.y,
                        placement.width as i32,
                        placement.height as i32,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                self.visible = true;
                self.placement = Some(placement);
            }
        }

        /// Immediately hides the overlay window without releasing GPU resources.
        pub(crate) fn hide(&mut self) {
            if self.visible {
                // SAFETY: `self.hwnd` is a live window owned by this thread.
                unsafe {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
                self.visible = false;
            }
        }

        pub(crate) fn pump_messages(&self) {
            let mut msg = MSG::default();
            // SAFETY: Draining queued Win32 messages for this thread's overlay HWND without blocking.
            unsafe {
                while PeekMessageW(&raw mut msg, self.hwnd, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&raw const msg);
                    DispatchMessageW(&raw const msg);
                }
            }
        }
    }

    impl Drop for OverlayWindow {
        fn drop(&mut self) {
            if !self.hwnd.is_null() {
                // SAFETY: Destroying the HWND owned by this struct on its creator thread.
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
                self.hwnd = null_mut();
            }
        }
    }

    /// GPU-resident `DirectComposition` + DXGI `SwapChain` + Direct2D + DirectWrite presentation stack.
    pub(crate) struct DirectCompositionPipeline {
        _d3d_device: ID3D11Device,
        _d3d_context: ID3D11DeviceContext,
        dcomp_device: IDCompositionDevice,
        _dcomp_target: IDCompositionTarget,
        _dcomp_visual: IDCompositionVisual,
        swap_chain: IDXGISwapChain1,
        renderer: D2DRenderer,
        target_bitmap: Option<ID2D1Bitmap1>,
        width: u32,
        height: u32,
    }

    fn create_swapchain_target_bitmap(
        d2d_context: &ID2D1DeviceContext,
        swap_chain: &IDXGISwapChain1,
    ) -> Result<ID2D1Bitmap1, String> {
        // SAFETY: Acquiring backbuffer 0 as an `IDXGISurface`.
        let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0) }
            .map_err(|e| format!("IDXGISwapChain1::GetBuffer(0) failed: {e}"))?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: ManuallyDrop::new(None),
        };
        // SAFETY: `surface` matches `DXGI_FORMAT_B8G8R8A8_UNORM` premultiplied format.
        unsafe { d2d_context.CreateBitmapFromDxgiSurface(&surface, Some(&raw const props)) }
            .map_err(|e| format!("CreateBitmapFromDxgiSurface failed: {e}"))
    }

    impl DirectCompositionPipeline {
        pub(crate) fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
            let (d3d_device, d3d_context) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast to IDXGIDevice failed: {e}"))?;
            // SAFETY: Querying DXGI adapter and factory from the valid DXGI device.
            let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter() }
                .map_err(|e| format!("IDXGIDevice::GetAdapter failed: {e}"))?;
            // SAFETY: Adapter's parent is the `IDXGIFactory2`.
            let dxgi_factory: IDXGIFactory2 = unsafe { adapter.GetParent() }
                .map_err(|e| format!("IDXGIAdapter::GetParent failed: {e}"))?;

            let renderer = D2DRenderer::new(&dxgi_device)?;

            // SAFETY: Creating DirectComposition device bound to our DXGI device.
            let dcomp_device: IDCompositionDevice =
                unsafe { DCompositionCreateDevice(&dxgi_device) }
                    .map_err(|e| format!("DCompositionCreateDevice failed: {e}"))?;
            // SAFETY: Binding DirectComposition topmost target to our `WS_EX_NOREDIRECTIONBITMAP` HWND.
            let dcomp_target = unsafe { dcomp_device.CreateTargetForHwnd(hwnd, true) }
                .map_err(|e| format!("CreateTargetForHwnd failed: {e}"))?;
            // SAFETY: Creating root visual node for the swapchain.
            let dcomp_visual = unsafe { dcomp_device.CreateVisual() }
                .map_err(|e| format!("CreateVisual failed: {e}"))?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width.max(1),
                Height: height.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: BOOL(0),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            // SAFETY: Creating composition swapchain for DirectComposition presentation.
            let swap_chain = unsafe {
                dxgi_factory.CreateSwapChainForComposition(&d3d_device, &raw const desc, None)
            }
            .map_err(|e| format!("CreateSwapChainForComposition failed: {e}"))?;

            // SAFETY: Binding swapchain to visual -> target root -> commit.
            unsafe {
                dcomp_visual
                    .SetContent(&swap_chain)
                    .map_err(|e| format!("IDCompositionVisual::SetContent failed: {e}"))?;
                dcomp_target
                    .SetRoot(&dcomp_visual)
                    .map_err(|e| format!("IDCompositionTarget::SetRoot failed: {e}"))?;
                dcomp_device
                    .Commit()
                    .map_err(|e| format!("IDCompositionDevice::Commit failed: {e}"))?;
            }

            let target_bitmap = create_swapchain_target_bitmap(renderer.context(), &swap_chain)?;
            Ok(Self {
                _d3d_device: d3d_device,
                _d3d_context: d3d_context,
                dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                swap_chain,
                renderer,
                target_bitmap: Some(target_bitmap),
                width: width.max(1),
                height: height.max(1),
            })
        }

        pub(crate) fn dimensions(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// Resizes the DXGI swapchain buffers and recreates the D2D target bitmap only when
        /// `(width, height)` actually changes.
        pub(crate) fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
            let (w, h) = (width.max(1), height.max(1));
            if (self.width, self.height) == (w, h) {
                return Ok(());
            }
            // Release all references to swapchain backbuffers before `ResizeBuffers`.
            // SAFETY: Clearing D2D target before dropping `target_bitmap`.
            unsafe { self.renderer.context().SetTarget(None) };
            self.target_bitmap = None;
            // SAFETY: All backbuffer references have been released; resizing flip-sequential chain.
            unsafe {
                self.swap_chain
                    .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
            }
            .map_err(|e| format!("IDXGISwapChain1::ResizeBuffers({w}x{h}) failed: {e}"))?;
            let bmp = create_swapchain_target_bitmap(self.renderer.context(), &self.swap_chain)?;
            self.target_bitmap = Some(bmp);
            self.width = w;
            self.height = h;
            // SAFETY: Committing composition update after resize.
            unsafe { self.dcomp_device.Commit() }
                .map_err(|e| format!("IDCompositionDevice::Commit after resize failed: {e}"))?;
            Ok(())
        }

        /// Renders `marks` onto the swapchain backbuffer via Direct2D/DirectWrite and presents it.
        pub(crate) fn render_and_present(&mut self, marks: &[Mark]) -> Result<(), String> {
            let Some(vp) = Viewport::new(self.width, self.height) else {
                return Err(format!(
                    "viewport {}x{} is invalid for overlay rendering",
                    self.width, self.height
                ));
            };
            let Some(target) = self.target_bitmap.as_ref() else {
                return Err("swapchain D2D target bitmap is missing".to_owned());
            };
            let clear_transparent = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            // SAFETY: Binding target bitmap, beginning D2D draw pass, and clearing transparent.
            unsafe {
                self.renderer.context().SetTarget(target);
                self.renderer.context().BeginDraw();
                self.renderer.context().SetTransform(&Matrix3x2::identity());
                self.renderer
                    .context()
                    .Clear(Some(&raw const clear_transparent));
            }
            self.renderer.render_marks(&vp, marks);
            // SAFETY: Ending D2D draw pass and unbinding target.
            let end_res = unsafe { self.renderer.context().EndDraw(None, None) };
            // SAFETY: Unbinding swapchain target after draw pass.
            unsafe { self.renderer.context().SetTarget(None) };
            end_res.map_err(|e| format!("ID2D1DeviceContext::EndDraw failed: {e}"))?;
            // SAFETY: Presenting swapchain frame immediately (`sync_interval = 0`).
            unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) }
                .ok()
                .map_err(|e| format!("IDXGISwapChain1::Present failed: {e}"))?;
            Ok(())
        }
    }

    impl Drop for DirectCompositionPipeline {
        fn drop(&mut self) {
            // SAFETY: Unbinding D2D target before releasing swapchain and D3D resources.
            unsafe { self.renderer.context().SetTarget(None) };
            self.target_bitmap = None;
        }
    }

    /// Offscreen GPU Direct2D + DirectWrite renderer producing premultiplied BGRA8 pixels
    /// identical to the live `DirectComposition` overlay (used by MCP `capture_screenshot` and tests).
    pub(crate) struct OffscreenRenderer {
        d3d_device: ID3D11Device,
        d3d_context: ID3D11DeviceContext,
        renderer: D2DRenderer,
    }

    impl OffscreenRenderer {
        pub(crate) fn new() -> Result<Self, String> {
            let (d3d_device, d3d_context) = create_d3d11_device()?;
            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| format!("cast to IDXGIDevice failed: {e}"))?;
            let renderer = D2DRenderer::new(&dxgi_device)?;
            Ok(Self {
                d3d_device,
                d3d_context,
                renderer,
            })
        }

        fn create_textures(
            &self,
            width: u32,
            height: u32,
        ) -> Result<(ID3D11Texture2D, ID3D11Texture2D), String> {
            let rt_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut rt_tex: Option<ID3D11Texture2D> = None;
            // SAFETY: Valid descriptor and output pointer for default GPU render-target texture.
            unsafe {
                self.d3d_device
                    .CreateTexture2D(&raw const rt_desc, None, Some(&raw mut rt_tex))
            }
            .map_err(|e| format!("CreateTexture2D(RT) failed: {e}"))?;
            let rt_tex = rt_tex.ok_or_else(|| "CreateTexture2D(RT) returned null".to_owned())?;

            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..rt_desc
            };
            let mut staging_tex: Option<ID3D11Texture2D> = None;
            // SAFETY: Valid descriptor and output pointer for CPU-readable staging texture.
            unsafe {
                self.d3d_device.CreateTexture2D(
                    &raw const staging_desc,
                    None,
                    Some(&raw mut staging_tex),
                )
            }
            .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
            let staging_tex =
                staging_tex.ok_or_else(|| "CreateTexture2D(staging) returned null".to_owned())?;
            Ok((rt_tex, staging_tex))
        }

        /// Renders `marks` onto a fresh offscreen BGRA8 GPU texture, reads it back to CPU,
        /// and drops the temporary GPU textures before returning.
        pub(crate) fn render_bgra(
            &mut self,
            vp: &Viewport,
            marks: &[Mark],
        ) -> Result<Vec<u8>, String> {
            let (w, h) = (vp.width, vp.height);
            let (rt_tex, staging_tex) = self.create_textures(w, h)?;
            let surface: IDXGISurface = rt_tex
                .cast()
                .map_err(|e| format!("cast RT texture to IDXGISurface failed: {e}"))?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            // SAFETY: Wrapping BGRA8 DXGI surface as D2D1 render target bitmap.
            let target = unsafe {
                self.renderer
                    .context()
                    .CreateBitmapFromDxgiSurface(&surface, Some(&raw const props))
            }
            .map_err(|e| format!("CreateBitmapFromDxgiSurface(offscreen) failed: {e}"))?;

            let clear_transparent = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            // SAFETY: Binding offscreen target, clearing transparent, drawing marks, and ending draw.
            unsafe {
                self.renderer.context().SetTarget(&target);
                self.renderer.context().BeginDraw();
                self.renderer.context().SetTransform(&Matrix3x2::identity());
                self.renderer
                    .context()
                    .Clear(Some(&raw const clear_transparent));
            }
            self.renderer.render_marks(vp, marks);
            // SAFETY: Ending draw pass and detaching target bitmap.
            let end_res = unsafe { self.renderer.context().EndDraw(None, None) };
            // SAFETY: Unbinding offscreen target before reading back GPU texture.
            unsafe { self.renderer.context().SetTarget(None) };
            end_res.map_err(|e| format!("ID2D1DeviceContext::EndDraw(offscreen) failed: {e}"))?;

            // SAFETY: Copying GPU render target to CPU-readable staging texture and mapping row 0.
            unsafe {
                self.d3d_context.CopyResource(&staging_tex, &rt_tex);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: `staging_tex` has `D3D11_USAGE_STAGING` and `D3D11_CPU_ACCESS_READ`.
            unsafe {
                self.d3d_context
                    .Map(&staging_tex, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))
            }
            .map_err(|e| format!("ID3D11DeviceContext::Map(READ) failed: {e}"))?;

            let row_bytes = (w * 4) as usize;
            let pitch = mapped.RowPitch as usize;
            let mut out = vec![0u8; row_bytes * (h as usize)];
            if !mapped.pData.is_null() {
                // SAFETY: `mapped.pData` is valid for `h` rows of stride `pitch` bytes until `Unmap`.
                unsafe {
                    let src_base = mapped.pData.cast::<u8>();
                    for y in 0..(h as usize) {
                        std::ptr::copy_nonoverlapping(
                            src_base.add(y * pitch),
                            out.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                }
            }
            // SAFETY: Matching `Unmap` for the earlier `Map(READ)`.
            unsafe {
                self.d3d_context.Unmap(&staging_tex, 0);
            }
            Ok(out)
        }
    }

    /// On-demand offscreen Direct2D render returning premultiplied BGRA8 pixels; drops all
    /// temporary GPU resources before returning so idle MCP memory remains zero.
    pub(crate) fn render_offscreen_bgra(vp: &Viewport, marks: &[Mark]) -> Result<Vec<u8>, String> {
        let mut renderer = OffscreenRenderer::new()?;
        renderer.render_bgra(vp, marks)
    }

    /// Queries the live physical-pixel client rectangle and foreground state of the Windows
    /// game window, updating `VisibilityInput` at up to 30 fps.
    fn sample_visibility(state: &OverlayState, live: &LiveState) -> VisibilityInput {
        let obs = live.snapshot();
        let enabled = state.enabled();
        let mark_count = state.marks_arc().len();
        let window = if !obs.window.found || obs.window.source != Some(CaptureSource::Window) {
            WindowPresence::Absent
        } else if let Some(hwnd) = obs.window.hwnd {
            if let Some(area) = game_window::client_area(hwnd) {
                if area.in_front {
                    WindowPresence::Foreground(OverlayPlacement {
                        x: area.origin.0,
                        y: area.origin.1,
                        width: area.size.0,
                        height: area.size.1,
                    })
                } else {
                    WindowPresence::Background
                }
            } else {
                // `client_area` returns `None` when the game window is minimized (`IsIconic`)
                // or no longer valid.
                WindowPresence::Minimized
            }
        } else if !obs.window.in_front {
            WindowPresence::Background
        } else if let (Some((x, y)), Some((width, height))) = (obs.window.origin, obs.window.size) {
            WindowPresence::Foreground(OverlayPlacement {
                x,
                y,
                width,
                height,
            })
        } else {
            WindowPresence::Absent
        };

        VisibilityInput {
            platform: TargetPlatform::Windows,
            enabled,
            paused: obs.paused,
            source: obs.window.source,
            window,
            mark_count,
        }
    }

    /// Dedicated Windows overlay host loop: tracks the game window at <= 30 fps (`ACTIVE_POLL`),
    /// keeps GPU buffers warm across brief `hide()` transitions, and tears down all GPU buffers
    /// on pause/disable/window-close/idle timeout (`release_buffers()`).
    pub(crate) fn run_host_loop(state: &OverlayState, live: &LiveState, stop: &AtomicBool) {
        // SAFETY: Physical-pixel coordinates for `SetWindowPos` and `client_area`.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let mut window: Option<OverlayWindow> = None;
        let mut pipeline: Option<DirectCompositionPipeline> = None;
        let mut lifecycle = BufferLifecycle::default();
        let mut last_rendered_gen: u64 = 0;
        let mut last_seq: u64 = 0;

        while !stop.load(Ordering::Acquire) {
            if let Some(win) = window.as_ref() {
                win.pump_messages();
            }

            let now = Instant::now();
            let input = sample_visibility(state, live);
            let action = lifecycle.step(&input, now);

            match action {
                BufferAction::Show(placement) => {
                    let marks = state.marks_arc();
                    let current_gen = state.generation();

                    if window.is_none() {
                        window = OverlayWindow::create().ok();
                    }
                    if let Some(win) = window.as_mut() {
                        let was_visible = win.is_visible();
                        let created = if pipeline.is_none() {
                            pipeline = DirectCompositionPipeline::new(
                                win.hwnd(),
                                placement.width,
                                placement.height,
                            )
                            .ok();
                            true
                        } else {
                            false
                        };

                        if let Some(pipe) = pipeline.as_mut() {
                            let size_changed =
                                pipe.dimensions() != (placement.width, placement.height);
                            let mut ok = true;
                            if size_changed
                                && pipe.resize(placement.width, placement.height).is_err()
                            {
                                ok = false;
                            }
                            let needs_render = created
                                || size_changed
                                || !was_visible
                                || current_gen != last_rendered_gen;
                            if ok && needs_render {
                                if pipe.render_and_present(&marks).is_ok() {
                                    last_rendered_gen = current_gen;
                                } else {
                                    ok = false;
                                }
                            }
                            if ok {
                                win.show_at(placement);
                            } else {
                                // Recover cleanly on device lost / recreate-target errors.
                                win.hide();
                                pipeline = None;
                                lifecycle.mark_released();
                                last_rendered_gen = 0;
                            }
                        }
                    }
                }
                BufferAction::HideOnly => {
                    if let Some(win) = window.as_mut() {
                        win.hide();
                    }
                }
                BufferAction::HideAndRelease => {
                    if let Some(win) = window.as_mut() {
                        win.hide();
                    }
                    if pipeline.is_some() {
                        pipeline = None;
                        last_rendered_gen = 0;
                    }
                }
            }
            let poll_delay = host_poll_delay(action, &input);

            state.wait_for_change(&mut last_seq, poll_delay);
        }

        // Clean shutdown: hide window, release GPU pipeline, and destroy HWND on this thread.
        if let Some(win) = window.as_mut() {
            win.hide();
        }
        drop(pipeline);
        drop(window);
    }

    /// Helper exported for unit tests on Windows to verify `OverlayWindow` style flags directly.
    #[cfg(test)]
    pub(crate) fn window_ex_style(win: &OverlayWindow) -> u32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW};
        // SAFETY: Reading extended window style bits of a live test HWND.
        unsafe { GetWindowLongPtrW(win.hwnd, GWL_EXSTYLE) as u32 }
    }

    #[cfg(test)]
    pub(crate) fn expected_overlay_ex_style_flags() -> (u32, u32, u32, u32, u32, u32) {
        (
            WS_EX_TOPMOST,
            WS_EX_LAYERED,
            WS_EX_TRANSPARENT,
            WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW,
            WS_EX_NOREDIRECTIONBITMAP,
        )
    }

    /// Creates a temporary topmost popup window using `overlay_ex_style() & !WS_EX_LAYERED`
    /// as a negative control in tests to verify omitting `WS_EX_LAYERED` breaks cross-thread
    /// `WindowFromPoint` pass-through even with `WS_EX_TRANSPARENT` and `HTTRANSPARENT`.
    #[cfg(test)]
    pub(crate) fn create_non_layered_control(
        placement: OverlayPlacement,
    ) -> Result<OverlayWindow, String> {
        ensure_window_class()?;
        // SAFETY: Physical-pixel coordinates match `OverlayWindow::create`.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        // SAFETY: `GetModuleHandleW(null)` returns the current module handle.
        let hinstance = unsafe { GetModuleHandleW(null()) };
        let ex_style = overlay_ex_style() & !WS_EX_LAYERED;
        // SAFETY: Creating a temporary non-layered control HWND on the test thread.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                WINDOW_CLASS_UTF16.as_ptr(),
                null(),
                WS_POPUP,
                placement.x,
                placement.y,
                placement.width as i32,
                placement.height as i32,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW(control) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut win = OverlayWindow {
            hwnd,
            visible: false,
            placement: None,
        };
        win.show_at(placement);
        win.pump_messages();
        Ok(win)
    }

    #[cfg(test)]
    pub(crate) fn rect_size_of_hwnd(win: &OverlayWindow) -> Option<(u32, u32)> {
        use windows_sys::Win32::{
            Foundation::RECT as SYS_RECT, UI::WindowsAndMessaging::GetClientRect,
        };
        let mut r = SYS_RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `r` is a valid local struct and `win.hwnd` is live.
        let ok = unsafe { GetClientRect(win.hwnd, &raw mut r) } != 0;
        ok.then(|| ((r.right - r.left) as u32, (r.bottom - r.top) as u32))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use image::{Rgb, RgbImage};

    use super::*;
    #[cfg(windows)]
    use crate::guide::{Align, Direction, ListItem, Mark, Role, Shape, Viewport};

    const SAMPLE_RECT: OverlayPlacement = OverlayPlacement {
        x: 100,
        y: 50,
        width: 1920,
        height: 1080,
    };

    fn valid_input() -> VisibilityInput {
        VisibilityInput {
            platform: TargetPlatform::Windows,
            enabled: true,
            paused: false,
            source: Some(CaptureSource::Window),
            window: WindowPresence::Foreground(SAMPLE_RECT),
            mark_count: 2,
        }
    }

    #[test]
    fn visibility_state_machine_enforces_windows_only_and_focus_rules() {
        let base = valid_input();
        assert_eq!(
            evaluate_visibility(&base),
            Some(SAMPLE_RECT),
            "visible when all Windows game-window conditions hold"
        );

        let mut non_win = base;
        non_win.platform = TargetPlatform::Other;
        assert_eq!(evaluate_visibility(&non_win), None, "hidden on non-Windows");

        for source in [None, Some(CaptureSource::Phone), Some(CaptureSource::Cast)] {
            let mut other = base;
            other.source = source;
            assert_eq!(
                evaluate_visibility(&other),
                None,
                "hidden for non-Window source {source:?}"
            );
        }

        let mut paused = base;
        paused.paused = true;
        assert_eq!(evaluate_visibility(&paused), None, "hidden while paused");

        let mut minimized = base;
        minimized.window = WindowPresence::Minimized;
        assert_eq!(
            evaluate_visibility(&minimized),
            None,
            "hidden while minimized"
        );

        let mut behind = base;
        behind.window = WindowPresence::Background;
        assert_eq!(
            evaluate_visibility(&behind),
            None,
            "hidden when game is not in front"
        );

        let mut disabled = base;
        disabled.enabled = false;
        assert_eq!(
            evaluate_visibility(&disabled),
            None,
            "hidden when overlay setting is false"
        );

        let mut empty = base;
        empty.mark_count = 0;
        assert_eq!(
            evaluate_visibility(&empty),
            None,
            "hidden when no marks are active"
        );

        let mut gone = base;
        gone.window = WindowPresence::Absent;
        assert_eq!(
            evaluate_visibility(&gone),
            None,
            "hidden when game window is closed"
        );

        let mut tiny = base;
        tiny.window = WindowPresence::Foreground(OverlayPlacement {
            x: 0,
            y: 0,
            width: 100,
            height: 60,
        });
        assert_eq!(
            evaluate_visibility(&tiny),
            None,
            "hidden for degenerate tiny window"
        );
    }

    #[test]
    fn host_poll_delay_caps_active_to_30fps_and_idles_when_unmarked() {
        assert!(
            ACTIVE_POLL >= Duration::from_millis(33),
            "ACTIVE_POLL must stay at or below 30 fps (got {ACTIVE_POLL:?})"
        );
        assert!(
            IDLE_POLL > ACTIVE_POLL,
            "IDLE_POLL must be slower than ACTIVE_POLL"
        );

        let active = valid_input();
        assert_eq!(
            host_poll_delay(BufferAction::Show(SAMPLE_RECT), &active),
            ACTIVE_POLL,
            "visible overlay tracks game window at ACTIVE_POLL"
        );
        assert_eq!(
            host_poll_delay(BufferAction::HideOnly, &active),
            ACTIVE_POLL,
            "warm hidden overlay keeps ACTIVE_POLL"
        );

        let mut background_with_marks = active;
        background_with_marks.window = WindowPresence::Background;
        assert_eq!(
            host_poll_delay(BufferAction::HideAndRelease, &background_with_marks),
            ACTIVE_POLL,
            "released overlay with live marks polls at ACTIVE_POLL for Alt-Tab return"
        );

        let mut other_screen = active;
        other_screen.mark_count = 0;
        assert_eq!(
            host_poll_delay(BufferAction::HideAndRelease, &other_screen),
            IDLE_POLL,
            "OtherScreen with no marks drops to IDLE_POLL because set_marks wakes via condvar"
        );

        let mut paused = active;
        paused.paused = true;
        assert_eq!(
            host_poll_delay(BufferAction::HideAndRelease, &paused),
            IDLE_POLL,
            "paused state uses IDLE_POLL"
        );
    }

    #[test]
    fn buffer_lifecycle_separates_hide_from_idle_and_immediate_release() {
        let mut lc = BufferLifecycle::new(Duration::from_secs(5));
        let t0 = Instant::now();
        let active = valid_input();

        // 1. First show allocates GPU buffers.
        assert_eq!(
            lc.step(&active, t0),
            BufferAction::Show(SAMPLE_RECT),
            "initial active state shows overlay"
        );
        assert!(!lc.is_released(), "buffers marked allocated when shown");

        // 2. Brief hide (e.g. rapid scrolling empties marks or short Alt-Tab) hides WITHOUT
        //    releasing GPU buffers.
        let mut brief_hide = active;
        brief_hide.mark_count = 0;
        assert_eq!(
            lc.step(&brief_hide, t0 + Duration::from_millis(500)),
            BufferAction::HideOnly,
            "brief empty marks keeps GPU buffers warm"
        );
        assert!(
            !lc.is_released(),
            "buffers stay warm before idle threshold elapses"
        );

        // 3. Returning to visible before 5s reuses existing GPU buffers without teardown.
        assert_eq!(
            lc.step(&active, t0 + Duration::from_secs(3)),
            BufferAction::Show(SAMPLE_RECT),
            "returning before idle threshold shows immediately"
        );

        // 4. Staying hidden continuously for >= 5s triggers `HideAndRelease`.
        let mut alt_tab = active;
        alt_tab.window = WindowPresence::Background;
        let hide_start = t0 + Duration::from_secs(4);
        assert_eq!(
            lc.step(&alt_tab, hide_start),
            BufferAction::HideOnly,
            "Alt-Tab starts idle timer with HideOnly"
        );
        assert_eq!(
            lc.step(&alt_tab, hide_start + Duration::from_secs(4)),
            BufferAction::HideOnly,
            "still HideOnly at 4s (< 5s)"
        );
        assert_eq!(
            lc.step(&alt_tab, hide_start + Duration::from_secs(5)),
            BufferAction::HideAndRelease,
            "releases GPU buffers after 5s continuous hide"
        );
        assert!(
            lc.is_released(),
            "buffers marked released after idle timeout"
        );

        // 5. Re-showing allocates again, then pause / disable / window-close / Phone release IMMEDIATELY.
        for (label, mutate) in [
            (
                "paused",
                (|i: &mut VisibilityInput| i.paused = true) as fn(&mut VisibilityInput),
            ),
            ("disabled", |i| i.enabled = false),
            ("window_closed", |i| i.window = WindowPresence::Absent),
            ("phone_source", |i| i.source = Some(CaptureSource::Phone)),
            ("cast_source", |i| i.source = Some(CaptureSource::Cast)),
        ] {
            assert_eq!(
                lc.step(&active, t0 + Duration::from_secs(20)),
                BufferAction::Show(SAMPLE_RECT),
                "re-show before testing immediate release for {label}"
            );
            let mut next = active;
            mutate(&mut next);
            assert_eq!(
                lc.step(&next, t0 + Duration::from_secs(20)),
                BufferAction::HideAndRelease,
                "{label} triggers immediate HideAndRelease without waiting 5s"
            );
            assert!(lc.is_released(), "{label} marks buffers released");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn stub_compositor_preserves_pixels_and_reports_active_marks() {
        use crate::guide::{Role, Shape};

        let state = OverlayState::new(true);
        state.set_marks(vec![Mark::frame(
            (100.0, 100.0, 300.0, 300.0),
            Shape::Slanted,
            Role::Pick,
        )]);
        let base = RgbImage::from_pixel(1280, 720, Rgb([12, 34, 56]));
        let result = state
            .compositor()
            .composite(&base, &LiveObservation::default());
        assert!(
            result.overlay_active,
            "active marks are reported without Direct2D"
        );
        assert_eq!(result.image, base);
        assert_eq!(
            result.overlay_meta,
            Some(json!({"mark_count": 1, "kinds": ["frame"], "renderer": "stub"}))
        );
    }

    #[test]
    fn premultiplied_bgra_blending_composites_accurately_over_rgb() {
        let mut img = RgbImage::from_pixel(2, 1, Rgb([100, 100, 100]));
        // Pixel 0: transparent (alpha=0) -> unchanged.
        // Pixel 1: 50% red premultiplied BGRA (B=0, G=0, R=128, A=128) over (100, 100, 100).
        let src = [0u8, 0, 0, 0, 0, 0, 128, 128];
        blend_premultiplied_bgra(&mut img, &src);
        assert_eq!(
            img.get_pixel(0, 0).0,
            [100, 100, 100],
            "transparent pixel leaves base untouched"
        );
        let [r, g, b] = img.get_pixel(1, 0).0;
        assert!(
            r > 170 && g < 60 && b < 60,
            "50% premultiplied red blends properly over grey, got [{r}, {g}, {b}]"
        );
    }

    fn assert_row_layout_invariants(
        label: &str,
        metrics: ListRowMetrics,
        expect_coin: bool,
        expect_detail: bool,
    ) {
        let layout = compute_list_row_layout(metrics);
        assert!(
            layout.bar.0 >= metrics.x && layout.bar.2 > layout.bar.0,
            "{label}: accent bar stays inside panel"
        );
        if let Some(item_rect) = layout.item_icon {
            assert!(
                item_rect.0 > layout.bar.2 && item_rect.2 < layout.label_x,
                "{label}: item icon sits strictly between accent bar and label"
            );
        }
        assert!(
            layout.label_w >= 0.0 && layout.label_w.is_finite(),
            "{label}: label width is non-negative and finite"
        );
        assert_eq!(
            layout.coin_icon.is_some(),
            expect_coin,
            "{label}: coin icon slot presence matches expectation"
        );
        assert_eq!(
            layout.detail.is_some(),
            expect_detail,
            "{label}: detail slot presence matches expectation"
        );
        if let Some(coin_rect) = layout.coin_icon {
            assert!(
                layout.label_x + layout.label_w < coin_rect.0,
                "{label}: label ends strictly left of coin icon ({} < {})",
                layout.label_x + layout.label_w,
                coin_rect.0
            );
            if let Some((detail_x, detail_w)) = layout.detail {
                assert!(
                    coin_rect.2 < detail_x,
                    "{label}: coin icon ends strictly left of detail ({} < {})",
                    coin_rect.2,
                    detail_x
                );
                assert!(
                    detail_x + detail_w <= metrics.x + metrics.width + 0.01,
                    "{label}: detail stays inside panel right edge"
                );
            } else {
                assert!(
                    coin_rect.2 <= metrics.x + metrics.width + 0.01,
                    "{label}: coin icon stays inside panel right edge"
                );
            }
        } else if let Some((detail_x, detail_w)) = layout.detail {
            assert!(
                layout.label_x + layout.label_w < detail_x,
                "{label}: label ends strictly left of detail"
            );
            assert!(
                detail_x + detail_w <= metrics.x + metrics.width + 0.01,
                "{label}: detail stays inside panel right edge"
            );
        }
    }

    #[test]
    fn fit_aspect_size_and_rect_handle_landscape_portrait_square_and_zero_boundaries() {
        // Landscape 146x116 (SchaleDB item/equipment/coin icon) fitted by height.
        let (lw, lh) = fit_aspect_size(100.0, 30.0, 146, 116);
        assert!(
            (lh - 30.0).abs() < 1e-4 && (lw - 30.0 * (146.0 / 116.0)).abs() < 1e-3,
            "landscape fits full height with 146:116 width, got {lw}x{lh}"
        );

        // School icon 168x152 fitted inside tighter width box centers vertically.
        let school_rect = fit_aspect_rect((10.0, 20.0, 31.0, 50.0), 168, 152);
        let sw = school_rect.2 - school_rect.0;
        let sh = school_rect.3 - school_rect.1;
        assert!(
            (sw - 21.0).abs() < 1e-4 && ((sw / sh) - (168.0 / 152.0)).abs() < 1e-3,
            "landscape constrained by width preserves 168:152 aspect ratio, got {sw}x{sh}"
        );
        let top_pad = school_rect.1 - 20.0;
        let bottom_pad = 50.0 - school_rect.3;
        assert!(
            (top_pad - bottom_pad).abs() < 1e-4 && top_pad > 0.0,
            "vertical letterbox padding is centered ({top_pad} vs {bottom_pad})"
        );

        // Portrait 100x200 inside square box centers horizontally.
        let portrait_rect = fit_aspect_rect((10.0, 20.0, 50.0, 60.0), 100, 200);
        let pw = portrait_rect.2 - portrait_rect.0;
        let ph = portrait_rect.3 - portrait_rect.1;
        assert!(
            (pw - 20.0).abs() < 1e-4 && (ph - 40.0).abs() < 1e-4,
            "portrait 100x200 fits 40x40 box as 20x40, got {pw}x{ph}"
        );
        let left_pad = portrait_rect.0 - 10.0;
        let right_pad = 50.0 - portrait_rect.2;
        assert!(
            (left_pad - right_pad).abs() < 1e-4 && (left_pad - 10.0).abs() < 1e-4,
            "horizontal pillarbox padding is centered ({left_pad} vs {right_pad})"
        );

        // Square 100x100 inside square box fills exact box.
        assert_eq!(
            fit_aspect_rect((4.0, 8.0, 28.0, 32.0), 100, 100),
            (4.0, 8.0, 28.0, 32.0),
            "square icon fills square target box exactly"
        );

        // Zero-size bitmaps and degenerate target boxes return zero area safely (no NaN/Inf).
        for (mw, mh, bw, bh) in [
            (40.0, 40.0, 0, 116),
            (40.0, 40.0, 146, 0),
            (40.0, 40.0, 0, 0),
            (0.0, 40.0, 146, 116),
            (40.0, 0.0, 146, 116),
            (-10.0, 40.0, 146, 116),
            (f32::NAN, 40.0, 146, 116),
            (f32::INFINITY, 40.0, 146, 116),
        ] {
            assert_eq!(
                fit_aspect_size(mw, mh, bw, bh),
                (0.0, 0.0),
                "degenerate fit_aspect_size({mw}, {mh}, {bw}, {bh}) returns (0, 0)"
            );
        }
        let zero_rect = fit_aspect_rect((10.0, 20.0, 50.0, 60.0), 0, 116);
        assert!(
            (zero_rect.2 - zero_rect.0).abs() < 1e-6 && (zero_rect.3 - zero_rect.1).abs() < 1e-6,
            "zero-size bitmap produces zero-area rect, got {zero_rect:?}"
        );
        let inv_rect = fit_aspect_rect((50.0, 60.0, 10.0, 20.0), 146, 116);
        assert!(
            (inv_rect.2 - inv_rect.0).abs() < 1e-6 && (inv_rect.3 - inv_rect.1).abs() < 1e-6,
            "inverted box produces zero-area rect, got {inv_rect:?}"
        );

        // Height-based icon sizing preserves full height for normal icons and caps ultra-wide ones.
        let (iw, ih) = icon_size_for_height(30.0, 146, 116).expect("146x116 valid");
        assert!((ih - 30.0).abs() < 1e-4 && ((iw / ih) - (146.0 / 116.0)).abs() < 1e-3);
        let (pw, ph) = icon_size_for_height(30.0, 100, 200).expect("portrait valid");
        assert!((ph - 30.0).abs() < 1e-4 && (pw - 15.0).abs() < 1e-4);
        let (uw, uh) = icon_size_for_height(30.0, 1000, 100).expect("ultra-wide valid");
        assert!(
            (uw - 30.0 * MAX_ICON_ASPECT).abs() < 1e-4 && ((uw / uh) - 10.0).abs() < 1e-3,
            "ultra-wide icon caps width at MAX_ICON_ASPECT while keeping 10:1 ratio, got {uw}x{uh}"
        );
        assert_eq!(icon_size_for_height(30.0, 0, 116), None);
        assert_eq!(icon_size_for_height(0.0, 146, 116), None);
    }

    #[test]
    fn plate_layout_preserves_icon_aspect_ratio_and_prevents_normal_shop_overlap() {
        let base = PlateMetrics {
            ax: 1134.0,
            ay: 130.0,
            height: 46.0,
            align: Align::Left,
            scale: 1.0,
            text_w: 94.0,
            icon_px: Some((146, 116)),
        };
        let wide = compute_plate_layout(base);
        let square = compute_plate_layout(PlateMetrics {
            icon_px: Some((116, 116)),
            ..base
        });
        let portrait = compute_plate_layout(PlateMetrics {
            icon_px: Some((100, 200)),
            ..base
        });
        let no_icon = compute_plate_layout(PlateMetrics {
            icon_px: None,
            ..base
        });
        let zero_icon = compute_plate_layout(PlateMetrics {
            icon_px: Some((0, 116)),
            ..base
        });

        let wide_icon = wide.icon.expect("landscape icon rect present");
        let wide_width = wide_icon.2 - wide_icon.0;
        let wide_height = wide_icon.3 - wide_icon.1;
        assert!(
            ((wide_width / wide_height) - (146.0 / 116.0)).abs() < 1e-3,
            "plate icon preserves 146:116 ratio (got {wide_width}x{wide_height})"
        );
        assert!(
            wide_icon.0 > wide.accent_bar.2 && wide.text_x > wide_icon.2,
            "plate icon sits strictly between accent bar and text"
        );
        let square_icon = square.icon.expect("square icon rect present");
        assert!(
            ((square_icon.2 - square_icon.0) - (square_icon.3 - square_icon.1)).abs() < 1e-4,
            "square bitmap yields square plate icon"
        );
        assert!(
            wide.width > square.width + 7.0 && wide.text_x > square.text_x + 7.0,
            "landscape icon expands plate width and advances text_x accordingly"
        );

        let portrait_icon = portrait.icon.expect("portrait icon rect present");
        assert!(
            (((portrait_icon.2 - portrait_icon.0) / (portrait_icon.3 - portrait_icon.1)) - 0.5)
                .abs()
                < 1e-3,
            "portrait bitmap yields 1:2 icon"
        );
        assert_eq!(no_icon.icon, None);
        assert_eq!(zero_icon, no_icon, "zero-size icon behaves like no icon");

        // Normal shop layout: credit plate (Align::Right at 1118) + orb plate (Align::Left at 1134)
        // must keep exact 16 px slanted gap and leave the filter button (x >= 1346) unobstructed.
        let credit = compute_plate_layout(PlateMetrics {
            ax: 1118.0,
            ay: 130.0,
            height: 46.0,
            align: Align::Right,
            scale: 1.0,
            text_w: 108.0,
            icon_px: Some((146, 116)),
        });
        let orb = compute_plate_layout(PlateMetrics {
            ax: 1134.0,
            ay: 130.0,
            height: 46.0,
            align: Align::Left,
            scale: 1.0,
            text_w: 108.0,
            icon_px: Some((146, 116)),
        });
        let overhang = credit.height * 0.5 * TAN_10_DEG;
        let credit_slanted_right = credit.left + credit.width + overhang;
        let orb_slanted_left = orb.left - overhang;
        let orb_slanted_right = orb.left + orb.width + overhang;
        assert!(
            (credit_slanted_right - 1118.0).abs() < 1e-3,
            "right-aligned credit plate slanted edge stops at anchor x=1118"
        );
        assert!(
            (orb_slanted_left - 1134.0).abs() < 1e-3,
            "left-aligned orb plate slanted edge starts at anchor x=1134"
        );
        assert!(
            (orb_slanted_left - credit_slanted_right - 16.0).abs() < 1e-3,
            "visual gap between credit and orb plates stays 16 px"
        );
        assert!(
            orb_slanted_right + 4.0 < 1346.0,
            "orb plate (including outer glow) stays clear of filter button at x=1346 (right={orb_slanted_right})"
        );
    }

    #[test]
    fn scrimmage_bottom_left_plate_clears_card_frame_corner_and_school_name_across_scales() {
        use crate::{
            guide::{self, Mark},
            scrimmage::{ACADEMY_CARDS, ScrimmageScreen, ScrimmageSeen},
            work::SchoolRow,
        };

        let schools = vec![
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
                students: 12.4,
                share: 0.33,
                first: false,
            },
            SchoolRow {
                exp: 80_000,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 123.4,
                share: 0.33,
                first: false,
            },
        ];
        let marks = guide::for_scrimmage(
            &ScrimmageSeen {
                screen: ScrimmageScreen::AcademySelect {
                    cards: ACADEMY_CARDS,
                },
                tickets: Some(6),
            },
            &schools,
        );
        let plates: Vec<_> = marks
            .iter()
            .filter_map(|m| match m {
                Mark::Plate {
                    at, height, align, ..
                } => Some((*at, *height, *align)),
                _ => None,
            })
            .collect();
        assert_eq!(plates.len(), 3, "AcademySelect emits 3 school plates");

        for scale in [1500.0 / 1920.0, 1.0, 2370.0 / 1920.0] {
            for (idx, (&(at, height, align), card)) in
                plates.iter().zip(ACADEMY_CARDS.iter()).enumerate()
            {
                let ax = at.0 * scale;
                let ay = at.1 * scale;
                let h = height * scale;
                let layout = compute_plate_layout(PlateMetrics {
                    ax,
                    ay,
                    height: h,
                    align,
                    scale,
                    text_w: 112.0 * scale,
                    icon_px: None,
                });
                let overhang = layout.height * 0.5 * TAN_10_DEG;
                let slanted_left = layout.left - overhang;
                let slanted_right = layout.left + layout.width + overhang;
                let plate_bottom = layout.top + layout.height;

                // Frame solid contrast rim extends 2.8 * scale inward; plate rim extends 0.9 * scale outward.
                let frame_rim_in = 2.8 * scale;
                let plate_rim_out = 0.9 * scale;
                let card_left = card.0 * scale;
                let card_bottom = card.3 * scale;
                let school_name_left = 1525.0 * scale;

                assert!(
                    (slanted_left - ax).abs() < 1e-2,
                    "scale {scale} school {idx}: Align::Left overhang aligns bottom-left corner at anchor x"
                );
                assert!(
                    slanted_left - plate_rim_out > card_left + frame_rim_in + 6.0 * scale,
                    "scale {scale} school {idx}: plate left edge clears urgent frame left rim"
                );
                assert!(
                    plate_bottom + plate_rim_out < card_bottom - frame_rim_in - 5.0 * scale,
                    "scale {scale} school {idx}: plate bottom edge clears urgent frame bottom rim"
                );
                assert!(
                    slanted_right + 4.0 * scale < school_name_left,
                    "scale {scale} school {idx}: plate right edge stays far left of school name"
                );
            }
        }
    }

    fn standard_row_metrics(
        item_icon_px: Option<(u32, u32)>,
        coin_icon_px: Option<(u32, u32)>,
        detail_col_w: f32,
        has_detail: bool,
    ) -> ListRowMetrics {
        ListRowMetrics {
            x: 556.0,
            y: 218.0,
            width: 360.0,
            row_h: 30.0,
            scale: 1.0,
            item_icon_px,
            coin_icon_px,
            detail_col_w,
            has_detail,
        }
    }

    #[test]
    fn list_row_layout_prevents_overlap_across_coin_icon_detail_and_narrow_widths() {
        let narrow = |px| ListRowMetrics {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            row_h: 20.0,
            scale: 0.5,
            item_icon_px: Some(px),
            coin_icon_px: Some(px),
            detail_col_w: 40.0,
            has_detail: true,
        };
        let cases = [
            (
                "multi-coin with detail (146x116 icons)",
                standard_row_metrics(Some((146, 116)), Some((146, 116)), 54.0, true),
                true,
                true,
            ),
            (
                "multi-coin without detail (reserved fallback)",
                standard_row_metrics(Some((146, 116)), Some((146, 116)), 0.0, false),
                true,
                false,
            ),
            (
                "single-coin without coin icon",
                standard_row_metrics(Some((146, 116)), None, 48.0, true),
                false,
                true,
            ),
            (
                "portrait and square icons",
                standard_row_metrics(Some((100, 200)), Some((100, 100)), 48.0, true),
                true,
                true,
            ),
            (
                "zero-size icons treated as absent",
                standard_row_metrics(Some((0, 116)), Some((146, 0)), 48.0, true),
                false,
                true,
            ),
            (
                "narrow panel width with square icons",
                narrow((100, 100)),
                true,
                true,
            ),
            (
                "narrow panel drops coin icon when wide icons leave insufficient label width",
                narrow((146, 116)),
                false,
                true,
            ),
        ];

        for (label, metrics, expect_coin, expect_detail) in cases {
            assert_row_layout_invariants(label, metrics, expect_coin, expect_detail);
        }
    }

    #[test]
    fn list_row_layout_preserves_icon_aspect_ratio_for_item_and_coin() {
        let wide_layout = compute_list_row_layout(standard_row_metrics(
            Some((146, 116)),
            Some((146, 116)),
            54.0,
            true,
        ));
        let item_rect = wide_layout.item_icon.expect("item icon present");
        let coin_rect = wide_layout.coin_icon.expect("coin icon present");
        for (name, rect) in [("item_icon", item_rect), ("coin_icon", coin_rect)] {
            let rect_w = rect.2 - rect.0;
            let rect_h = rect.3 - rect.1;
            assert!(
                (rect_h - 30.0 * 0.72).abs() < 1e-4
                    && ((rect_w / rect_h) - (146.0 / 116.0)).abs() < 1e-3,
                "{name} renders at full height with 146:116 aspect ratio (got {rect_w}x{rect_h})"
            );
        }
    }

    #[test]
    fn seek_layout_mirrors_up_and_down_and_keeps_pills_non_overlapping() {
        let up = compute_seek_layout(SeekMetrics {
            cx: 1400.0,
            cy: 138.0,
            direction: Direction::Up,
            scale: 1.0,
            vp_width: 1920.0,
            vp_height: 1080.0,
            rank_text_w: Some(22.0),
            label_text_w: 48.0,
            detail_text_w: Some(36.0),
        });
        assert!(
            up.height >= 74.0 && up.width >= 156.0,
            "up seek panel has legible dimensions: {}x{}",
            up.width,
            up.height
        );
        assert!(
            up.top >= 92.0 && up.top + up.height <= 185.0,
            "up seek sits cleanly between top bar (85) and tabs (196): y={}..{}",
            up.top,
            up.top + up.height
        );
        assert!(
            up.chevron_dir < 0.0
                && up.secondary_chevron_y < up.primary_chevron_y
                && up.primary_chevron_y + up.chevron_drop < up.row_top,
            "up seek places secondary chevron above primary chevron and both above info row"
        );
        let rank = up.rank_pill.expect("rank pill present");
        let detail = up.detail_pill.expect("detail pill present");
        assert!(
            rank.0 >= up.left
                && rank.2 < up.label_x
                && up.label_x + up.label_w < detail.0
                && detail.2 <= up.left + up.width,
            "rank pill, label, and detail pill sit strictly left-to-right inside panel"
        );

        let down = compute_seek_layout(SeekMetrics {
            cx: 1400.0,
            cy: 1004.0,
            direction: Direction::Down,
            scale: 1.0,
            vp_width: 1920.0,
            vp_height: 1080.0,
            rank_text_w: None,
            label_text_w: 48.0,
            detail_text_w: None,
        });
        assert!(
            down.top >= 956.0 && down.top + down.height <= 1070.0,
            "down seek sits cleanly below stage list (942) and inside 1080p bottom: y={}..{}",
            down.top,
            down.top + down.height
        );
        assert!(
            down.chevron_dir > 0.0
                && down.row_top + down.row_h < down.primary_chevron_y - down.chevron_drop
                && down.primary_chevron_y < down.secondary_chevron_y,
            "down seek places info row above primary chevron and secondary chevron below primary"
        );
        assert!(
            down.rank_pill.is_none() && down.detail_pill.is_none(),
            "optional rank and detail pills omitted when absent"
        );

        // Edge clamping keeps slanted panel inside narrow viewport bounds.
        let clamped = compute_seek_layout(SeekMetrics {
            cx: 20.0,
            cy: 10.0,
            direction: Direction::Up,
            scale: 1.0,
            vp_width: 640.0,
            vp_height: 360.0,
            rank_text_w: None,
            label_text_w: 60.0,
            detail_text_w: None,
        });
        let overhang = clamped.height * 0.5 * TAN_10_DEG;
        assert!(
            clamped.left - overhang >= 4.0 && clamped.top >= 4.0,
            "slanted seek panel clamps cleanly inside viewport edges: left={}, top={}",
            clamped.left,
            clamped.top
        );
    }

    #[cfg(windows)]
    fn sample_eight_marks() -> Vec<Mark> {
        vec![
            Mark::ranked_frame(
                (180.0, 220.0, 420.0, 460.0),
                Shape::Slanted,
                Role::Urgent,
                1,
            ),
            Mark::ranked_frame((460.0, 220.0, 700.0, 460.0), Shape::Slanted, Role::Pick, 2),
            Mark::frame(
                (740.0, 220.0, 980.0, 460.0),
                Shape::Rounded,
                Role::Recommend,
            ),
            Mark::icon_plate(
                (300.0, 520.0),
                44.0,
                Align::Center,
                Role::Recommend,
                "item_icon_credit",
                "12.5人分",
            ),
            Mark::plate(
                (620.0, 520.0),
                40.0,
                Align::Left,
                Role::Warn,
                "あと 3 回購入",
            ),
            Mark::plate((1180.0, 520.0), 40.0, Align::Right, Role::Good, "在庫十分"),
            Mark::list(
                (40.0, 620.0),
                320.0,
                "予約リスト",
                Role::Recommend,
                vec![
                    ListItem::new("秘伝ノート", Role::Pick)
                        .with_icon("item_icon_secrettech")
                        .with_detail("x1"),
                    ListItem::new("最上級レポート", Role::Urgent).with_detail("残り5回"),
                    ListItem::new("クレジット", Role::Good)
                        .with_detail("済")
                        .with_done(true),
                ],
            ),
            Mark::arrow(
                (1760.0, 540.0),
                68.0,
                Direction::Right,
                Role::Recommend,
                Some("Area 24 (2件)".to_owned()),
            ),
            Mark::seek(
                (1400.0, 138.0),
                Direction::Up,
                Role::Pick,
                Some(1),
                "14-1",
                Some("他1件".to_owned()),
            ),
            Mark::seek(
                (1400.0, 1004.0),
                Direction::Down,
                Role::Urgent,
                None,
                "14-5",
                None,
            ),
        ]
    }

    #[cfg(windows)]
    fn alpha_in_region(bgra: &[u8], width: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> (u8, usize) {
        let mut max_a = 0u8;
        let mut non_zero = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let a = bgra[((y * width + x) * 4 + 3) as usize];
                if a > 0 {
                    non_zero += 1;
                    max_a = max_a.max(a);
                }
            }
        }
        (max_a, non_zero)
    }

    #[cfg(windows)]
    #[test]
    fn directcomposition_live_pipeline_renders_multiple_frames_and_resizes_cleanly() {
        let mut win = win::OverlayWindow::create().expect("DirectComposition overlay HWND creates");
        let ex_style = win::window_ex_style(&win);
        let (topmost, layered, transparent, noactivate, toolwindow, noredir) =
            win::expected_overlay_ex_style_flags();
        let expected = topmost | layered | transparent | noactivate | toolwindow | noredir;
        assert_eq!(
            win::overlay_ex_style(),
            expected,
            "overlay_ex_style helper includes all click-through and DirectComposition flags"
        );
        assert_eq!(
            ex_style & expected,
            expected,
            "live overlay HWND carries all click-through and DirectComposition extended styles"
        );

        let mut pipe = win::DirectCompositionPipeline::new(win.hwnd(), 1280, 720)
            .expect("DirectComposition + DXGI SwapChain + D2D + DWrite initializes");

        let marks_f1 = vec![Mark::ranked_frame(
            (200.0, 200.0, 500.0, 450.0),
            Shape::Slanted,
            Role::Urgent,
            1,
        )];
        let marks_f2 = vec![Mark::icon_plate(
            (960.0, 540.0),
            44.0,
            Align::Center,
            Role::Recommend,
            "item_icon_credit",
            "8.2人分",
        )];
        let marks_f3 = sample_eight_marks();

        pipe.render_and_present(&marks_f1)
            .expect("frame 1 render + Present succeeds");
        pipe.render_and_present(&marks_f2)
            .expect("frame 2 render + Present succeeds");
        pipe.render_and_present(&marks_f3)
            .expect("frame 3 render + Present succeeds");

        // Resize to 1920x1080 and render again without tearing down the pipeline.
        pipe.resize(1920, 1080)
            .expect("swapchain ResizeBuffers to 1920x1080 succeeds");
        assert_eq!(
            pipe.dimensions(),
            (1920, 1080),
            "pipeline dimensions updated after resize"
        );
        pipe.render_and_present(&marks_f3)
            .expect("post-resize render + Present succeeds");

        // No-op resize with identical dimensions succeeds cleanly.
        pipe.resize(1920, 1080).expect("idempotent resize succeeds");

        // Ensure window remains hidden in test (we never called show_at) and cleans up cleanly.
        assert!(!win.is_visible(), "test overlay window stayed hidden");
        assert!(
            win::rect_size_of_hwnd(&win).is_some(),
            "overlay HWND remains valid until drop"
        );
        win.hide();
        drop(pipe);
        drop(win);
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_renderer_paints_all_tactical_hud_primitives_with_transparent_interior() {
        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let marks = sample_eight_marks();
        let bgra =
            win::render_offscreen_bgra(&vp, &marks).expect("offscreen Direct2D render succeeds");
        assert_eq!(
            bgra.len(),
            1920 * 1080 * 4,
            "offscreen buffer matches 1920x1080 BGRA8 size"
        );

        // 1. Frame #1 (180..420, 220..460): glowing border is painted while center interior is 100% transparent.
        let (border_a, border_px) = alpha_in_region(&bgra, 1920, 240, 212, 360, 228);
        assert!(
            border_a > 200 && border_px > 200,
            "frame top border glow is strongly visible (max_a={border_a}, px={border_px})"
        );
        let (interior_a, interior_px) = alpha_in_region(&bgra, 1920, 240, 280, 360, 400);
        assert_eq!(
            (interior_a, interior_px),
            (0, 0),
            "frame interior must remain 100% transparent"
        );

        // 2. Rank badge `#1` near top-left corner of Frame #1 (slanted top edge shifted right by ~21px).
        let (badge_a, badge_px) = alpha_in_region(&bgra, 1920, 195, 205, 260, 240);
        assert!(
            badge_a > 220 && badge_px > 200,
            "rank badge #1 painted at top-left corner (max_a={badge_a}, px={badge_px})"
        );

        // 3. Icon + Japanese text plate at (300, 520).
        let (plate_a, plate_px) = alpha_in_region(&bgra, 1920, 220, 498, 380, 542);
        assert!(
            plate_a > 210 && plate_px > 1000,
            "plate with icon and Japanese text painted (max_a={plate_a}, px={plate_px})"
        );

        // 4. Vertical list panel at (40, 620), width 320.
        let (list_a, list_px) = alpha_in_region(&bgra, 1920, 44, 624, 356, 740);
        assert!(
            list_a > 210 && list_px > 10_000,
            "vertical list panel painted (max_a={list_a}, px={list_px})"
        );

        // 5. Directional arrow + guidance plate at (1760, 540).
        let (arrow_a, arrow_px) = alpha_in_region(&bgra, 1920, 1720, 505, 1800, 575);
        assert!(
            arrow_a > 210 && arrow_px > 400,
            "directional chevron arrow painted (max_a={arrow_a}, px={arrow_px})"
        );
        let (arrow_label_a, arrow_label_px) = alpha_in_region(&bgra, 1920, 1690, 580, 1830, 616);
        assert!(
            arrow_label_a > 200 && arrow_label_px > 500,
            "arrow guidance label plate painted (max_a={arrow_label_a}, px={arrow_label_px})"
        );

        // 6. Empty corner of screen stays completely transparent.
        let (corner_a, corner_px) = alpha_in_region(&bgra, 1920, 1800, 10, 1900, 110);
        assert_eq!(
            (corner_a, corner_px),
            (0, 0),
            "unmarked region remains completely transparent"
        );
    }

    #[cfg(windows)]
    fn proj_top_box(vp: &Viewport, (x0, y0, x1, y1): (f32, f32, f32, f32)) -> (u32, u32, u32, u32) {
        let (px0, py0) = vp.point((x0, y0), crate::screen::Anchor::Top);
        let (px1, py1) = vp.point((x1, y1), crate::screen::Anchor::Top);
        (
            (px0.floor().max(0.0) as u32).min(vp.width),
            (py0.floor().max(0.0) as u32).min(vp.height),
            (px1.ceil().max(0.0) as u32).min(vp.width),
            (py1.ceil().max(0.0) as u32).min(vp.height),
        )
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_composites_normal_shop_fixture() {
        use std::path::Path;

        use crate::{Recognizer, guide};

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let recognizer = Recognizer::embedded().expect("embedded recognizer loads");
        let normal_img = image::open(root.join("tests/fixtures/titles/shop-normal.png"))
            .expect("shop-normal fixture loads")
            .to_rgb8();
        let (nw, nh) = normal_img.dimensions();
        let nvp = Viewport::new(nw, nh).expect("normal shop viewport valid");
        let work = recognizer.work_rows(&[], &[], Some(50_000_000));
        let kinds = recognizer.kinds(&[], &[]);
        let orbs = kinds.enhancements.iter().find(|e| e.category == "Exp");
        let normal_marks = guide::for_normal_shop(&work.commissions, orbs);
        assert_eq!(normal_marks.len(), 2, "normal shop emits 2 plates");

        let normal_bgra = win::render_offscreen_bgra(&nvp, &normal_marks)
            .expect("offscreen render on shop-normal succeeds");
        let mut normal_comp = normal_img.clone();
        blend_premultiplied_bgra(&mut normal_comp, &normal_bgra);
        assert_ne!(
            normal_comp, normal_img,
            "composited shop-normal fixture differs from raw fixture"
        );

        let (cx0, cy0, cx1, cy1) = proj_top_box(&nvp, (960.0, 106.0, 1118.0, 154.0));
        let (ca, cpx) = alpha_in_region(&normal_bgra, nw, cx0, cy0, cx1, cy1);
        assert!(
            ca > 200 && cpx > 500,
            "credit plate painted cleanly left of split (max_a={ca}, px={cpx})"
        );
        let (ox0, oy0, ox1, oy1) = proj_top_box(&nvp, (1134.0, 106.0, 1320.0, 154.0));
        let (oa, opx) = alpha_in_region(&normal_bgra, nw, ox0, oy0, ox1, oy1);
        assert!(
            oa > 200 && opx > 500,
            "orb plate painted cleanly left of filter button (max_a={oa}, px={opx})"
        );
        let (gx0, gy0, gx1, gy1) = proj_top_box(&nvp, (1123.0, 106.0, 1129.0, 154.0));
        let (ga, gpx) = alpha_in_region(&normal_bgra, nw, gx0, gy0, gx1, gy1);
        assert_eq!(
            (ga, gpx),
            (0, 0),
            "visual gap between credit and orb plates remains completely clear"
        );
        let (fx0, fy0, fx1, fy1) = proj_top_box(&nvp, (1346.0, 100.0, 1560.0, 165.0));
        let (fa, fpx) = alpha_in_region(&normal_bgra, nw, fx0, fy0, fx1, fy1);
        assert_eq!(
            (fa, fpx),
            (0, 0),
            "filter button region remains completely unobstructed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_composites_scrimmage_academy_select_bottom_left_plates() {
        use std::path::Path;

        use crate::{
            guide,
            screen::Anchor,
            scrimmage::{ACADEMY_CARDS, ScrimmageScreen, ScrimmageSeen},
            work::SchoolRow,
        };

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let img = image::open(root.join("tests/fixtures/titles/gakuen-koryukai.png"))
            .expect("gakuen-koryukai fixture loads")
            .to_rgb8();
        let (w, h) = img.dimensions();
        let vp = Viewport::new(w, h).expect("scrimmage viewport valid");
        let schools = vec![
            SchoolRow {
                exp: 50_000,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 7.5,
                share: 0.35,
                first: false,
            },
            SchoolRow {
                exp: 19_900,
                about: false,
                rate: 1.5,
                exp_each: 10_000,
                students: 2.985,
                share: 0.35,
                first: true,
            },
            SchoolRow {
                exp: 80_000,
                about: true,
                rate: 1.5,
                exp_each: 10_000,
                students: 12.0,
                share: 0.30,
                first: false,
            },
        ];
        let marks = guide::for_scrimmage(
            &ScrimmageSeen {
                screen: ScrimmageScreen::AcademySelect {
                    cards: ACADEMY_CARDS,
                },
                tickets: Some(6),
            },
            &schools,
        );
        let bgra = win::render_offscreen_bgra(&vp, &marks)
            .expect("offscreen render on gakuen-koryukai succeeds");

        let proj_mid_box = |area: (f32, f32, f32, f32)| -> (u32, u32, u32, u32) {
            let (px0, py0) = vp.point((area.0, area.1), Anchor::Middle);
            let (px1, py1) = vp.point((area.2, area.3), Anchor::Middle);
            (
                (px0.floor().max(0.0) as u32).min(w),
                (py0.floor().max(0.0) as u32).min(h),
                (px1.ceil().max(0.0) as u32).min(w),
                (py1.ceil().max(0.0) as u32).min(h),
            )
        };

        for (idx, card) in ACADEMY_CARDS.iter().enumerate() {
            let (px0, py0, px1, py1) =
                proj_mid_box((card.0 + 14.0, card.3 - 52.0, card.0 + 128.0, card.3 - 12.0));
            let (pa, ppx) = alpha_in_region(&bgra, w, px0, py0, px1, py1);
            assert!(
                pa > 200 && ppx > 1000,
                "school {idx} bottom-left plate rendered solidly (max_a={pa}, px={ppx})"
            );

            // Clear gap between card left/bottom edge and the plate body stays free of dark-glass fill.
            let (gx0, gy0, gx1, gy1) =
                proj_mid_box((card.0 + 18.0, card.3 - 7.5, card.0 + 115.0, card.3 - 5.0));
            let (ga, _) = alpha_in_region(&bgra, w, gx0, gy0, gx1, gy1);
            assert!(
                ga < 140,
                "school {idx} gap below bottom-left plate stays clear of opaque plate body (max_a={ga})"
            );

            // School name area stays completely transparent.
            let (nx0, ny0, nx1, ny1) = proj_mid_box((1550.0, card.1 + 16.0, 1840.0, card.3 - 16.0));
            let (na, npx) = alpha_in_region(&bgra, w, nx0, ny0, nx1, ny1);
            assert_eq!(
                (na, npx),
                (0, 0),
                "school {idx} name region must have zero overlay alpha"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_plate_preserves_native_aspect_ratio_of_landscape_icon() {
        // Measure native gold-pixel bounding box ratio of `currency_icon_gold` (146x116).
        let (bytes, _) = crate::icon("currency_icon_gold").expect("credit icon embedded");
        let src_rgba = image::load_from_memory(bytes)
            .expect("credit icon decodes")
            .to_rgba8();
        let (mut s_min_x, mut s_max_x, mut s_min_y, mut s_max_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for (x, y, px) in src_rgba.enumerate_pixels() {
            let [r, g, b, a] = px.0;
            if a > 128 && r > b.saturating_add(40) && g > b.saturating_add(20) {
                s_min_x = s_min_x.min(x);
                s_max_x = s_max_x.max(x);
                s_min_y = s_min_y.min(y);
                s_max_y = s_max_y.max(y);
            }
        }
        let src_ratio = (s_max_x - s_min_x + 1) as f32 / (s_max_y - s_min_y + 1) as f32;

        // Render a tall plate with `currency_icon_gold` and Neutral (slate-blue) border so only
        // the icon produces gold pixels.
        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let mark = Mark::icon_plate(
            (200.0, 200.0),
            100.0,
            Align::Left,
            Role::Neutral,
            "currency_icon_gold",
            "12.5人分",
        );
        let bgra = win::render_offscreen_bgra(&vp, &[mark]).expect("offscreen plate renders");

        let (mut r_min_x, mut r_max_x, mut r_min_y, mut r_max_y) = (u32::MAX, 0u32, u32::MAX, 0u32);
        for y in 140..260u32 {
            for x in 200..360u32 {
                let idx = ((y * 1920 + x) * 4) as usize;
                let (blue, green, red, alpha) =
                    (bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]);
                if alpha > 128 && red > blue.saturating_add(40) && green > blue.saturating_add(20) {
                    r_min_x = r_min_x.min(x);
                    r_max_x = r_max_x.max(x);
                    r_min_y = r_min_y.min(y);
                    r_max_y = r_max_y.max(y);
                }
            }
        }
        assert!(
            r_max_x > r_min_x && r_max_y > r_min_y,
            "rendered credit icon gold pixels detected"
        );
        let rendered_ratio = (r_max_x - r_min_x + 1) as f32 / (r_max_y - r_min_y + 1) as f32;
        assert!(
            (rendered_ratio - src_ratio).abs() / src_ratio < 0.06,
            "rendered plate icon preserves source aspect ratio (src={src_ratio:.3}, rendered={rendered_ratio:.3})"
        );
    }

    #[cfg(windows)]
    fn verify_month_end_fixture(
        recognizer: &crate::Recognizer,
        fixture_rel: &str,
        expected_shop: &str,
    ) {
        use std::collections::{BTreeMap, BTreeSet, HashMap};
        use std::path::Path;

        use crate::{guide, shop::Shelf, strategy::Reserve};

        let img = image::open(Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture_rel))
            .expect("month-end shop fixture loads")
            .to_rgb8();
        let (w, h) = img.dimensions();
        let vp = Viewport::new(w, h).expect("month-end shop viewport valid");
        let seen = recognizer
            .read_shop(&img)
            .expect("recognizer reads month-end shop fixture");
        assert_eq!(seen.shop, expected_shop, "{fixture_rel}: expected shop");
        assert!(seen.cards.len() >= 3, "{fixture_rel}: >= 3 visible cards");

        let shelves = BTreeMap::from([(
            seen.shop.to_owned(),
            Shelf {
                read_at: "2026-12-06 10:00:00".to_owned(),
                offers: seen.offers.clone(),
                held: seen.held.clone(),
            },
        )]);
        let shop_rows = recognizer.shop_rows(&shelves, &HashMap::new());
        let reserved_cards = [&seen.cards[0], &seen.cards[1]];
        let reserved: BTreeSet<Reserve> = reserved_cards
            .iter()
            .map(|c| Reserve {
                shop: seen.shop.to_owned(),
                id: c.id,
                coin: c.coin.clone(),
            })
            .collect();
        let plan_shops = recognizer.month_end(&shop_rows, &[], |_| None, &reserved);
        let marks =
            guide::for_month_end_shop(seen.shop, &plan_shops, &shop_rows, &reserved, &seen.cards);
        assert_eq!(marks.len(), 3, "{fixture_rel}: 1 list + 2 buy frames");
        let expected_multi_coin = matches!(expected_shop, "総力戦" | "大決戦");
        if let Mark::List { items, .. } = &marks[0] {
            for item in items {
                assert!(
                    item.icon.is_some() && !item.label.ends_with("コイン"),
                    "{fixture_rel}: list row '{}' has resolved icon and item name",
                    item.label
                );
                assert_eq!(
                    item.coin_icon.is_some(),
                    expected_multi_coin,
                    "{fixture_rel}: coin_icon presence matches multi-coin shop ({expected_shop})"
                );
                assert!(
                    !item.detail.as_deref().is_some_and(|d| d.contains("レア")),
                    "{fixture_rel}: detail must not contain レア text prefix"
                );
            }
        }

        let bgra = win::render_offscreen_bgra(&vp, &marks)
            .expect("offscreen Direct2D render on month-end fixture succeeds");
        let mut composed = img.clone();
        blend_premultiplied_bgra(&mut composed, &bgra);
        assert_ne!(composed, img, "{fixture_rel}: overlay alters pixels");

        let (lx0, ly0, lx1, ly1) = proj_top_box(&vp, (560.0, 188.0, 912.0, 275.0));
        let (la, lpx) = alpha_in_region(&bgra, w, lx0, ly0, lx1, ly1);
        assert!(
            la > 210 && lpx > 5_000,
            "{fixture_rel}: reservation list painted on left (max_a={la}, px={lpx})"
        );

        for card in reserved_cards {
            let (bx0, by0, bx1, by1) = card.buy_area;
            let (tx0, ty0, tx1, ty1) =
                proj_top_box(&vp, (bx0 + 20.0, by0 - 6.0, bx1 - 20.0, by0 + 6.0));
            let (ba, bpx) = alpha_in_region(&bgra, w, tx0, ty0, tx1, ty1);
            assert!(
                ba > 200 && bpx > 100,
                "{fixture_rel}: reserved buy button border painted (max_a={ba}, px={bpx})"
            );
            let (ix0, iy0, ix1, iy1) =
                proj_top_box(&vp, (bx0 + 24.0, by0 + 24.0, bx1 - 24.0, by1 - 24.0));
            assert_eq!(
                alpha_in_region(&bgra, w, ix0, iy0, ix1, iy1),
                (0, 0),
                "{fixture_rel}: reserved buy button interior remains transparent"
            );
        }

        let (ux0, uy0, ux1, uy1) = seen.cards[2].buy_area;
        let (px0, py0, px1, py1) =
            proj_top_box(&vp, (ux0 + 10.0, uy0 + 10.0, ux1 - 10.0, uy1 - 10.0));
        assert_eq!(
            alpha_in_region(&bgra, w, px0, py0, px1, py1),
            (0, 0),
            "{fixture_rel}: unreserved card purchase area stays unpainted"
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_composites_month_end_shop_fixtures() {
        let recognizer = crate::Recognizer::embedded().expect("embedded recognizer loads");
        verify_month_end_fixture(
            &recognizer,
            "tests/fixtures/shops/souryokusen-2-eval.png",
            "総力戦",
        );
        verify_month_end_fixture(&recognizer, "tests/fixtures/shops/daikessen.png", "大決戦");
        verify_month_end_fixture(
            &recognizer,
            "tests/fixtures/shops/shimeitehai.png",
            "指名手配",
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_4x3_1280x960_normal_shop_plates_stay_clear_of_filter() {
        use crate::{
            guide::{TOP_ORB_ICON, for_normal_shop},
            kinds::Enhancement,
            work::{CommissionRow, HeldCell, Raise},
        };

        let (w, h) = (1280u32, 960u32);
        let vp = Viewport::new(w, h).expect("1280x960 4:3 viewport valid");
        let comm = CommissionRow {
            credits_name: "クレジット回収".to_owned(),
            reports_name: "拠点防衛".to_owned(),
            credits: Some(1_284_500_000),
            credits_each: 10_000_000,
            credit_students: Some(128.45),
            report_tiers: [None, None, None, None],
            report_exp: 0,
            report_about: false,
            exp_each: 1_000_000,
            report_students: 0.0,
        };
        let orbs = Enhancement {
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
                exp: 12_394_000,
                about: false,
                rate: 1.0,
                exp_each: 100_000,
                students: 123.94,
            },
        };
        let marks = for_normal_shop(&comm, Some(&orbs));
        let bgra = win::render_offscreen_bgra(&vp, &marks).expect("4:3 normal shop renders");
        let mut lit = 0usize;
        for y in 0..h {
            for x in 0..w {
                if bgra[((y * w + x) * 4 + 3) as usize] > 16 {
                    lit += 1;
                    assert!(
                        (618..896).contains(&x) && (64..112).contains(&y),
                        "4:3 normal shop pixel ({x}, {y}) outside header gap [618..896, 64..112]"
                    );
                }
            }
        }
        assert!(lit > 3_000, "4:3 normal shop plates painted");
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_4x3_1280x960_month_end_shop_clips_row3_above_footer() {
        use std::collections::BTreeSet;

        use crate::{
            guide::for_month_end_shop,
            shop::{Bar, VisibleCard, buy_area},
            strategy::{PlanCard, PlanCoin, PlanShop},
        };

        let (w, h) = (1280u32, 960u32);
        let vp = Viewport::new(w, h).expect("1280x960 4:3 viewport valid");
        let canvas = RgbImage::new(w, h);
        let row3_bar = Bar {
            left: 627,
            right: 767,
            top: 785,
            bottom: 798,
        };
        let visible = vec![VisibleCard {
            id: 3023,
            coin: "総力戦コイン".to_owned(),
            left: 6,
            eleph: false,
            icon_area: crate::shop::icon_area(&canvas, &row3_bar).expect("row 3 icon_area valid"),
            buy_area: buy_area(&canvas, &row3_bar).expect("row 3 buy_area valid"),
        }];
        let plan_shop = PlanShop {
            name: "総力戦".to_owned(),
            read_at: Some("2026-12-08 14:00:00".to_owned()),
            coins: vec![PlanCoin {
                name: "総力戦コイン".to_owned(),
                icon: "item_icon_raidcoin".to_owned(),
                held: None,
                need: 0,
                short: false,
            }],
            cards: vec![PlanCard {
                id: 3023,
                name: "最上級戦術教育BD（トリニティ）".to_owned(),
                icon: "item_icon_material_exskill_trinity_3".to_owned(),
                coin: 0,
                left: 6,
                price: Some(100),
                amount: Some(1),
                reserved: true,
                barred: false,
                held: None,
                eleph: false,
                rarity: None,
            }],
        };
        let marks = for_month_end_shop("総力戦", &[plan_shop], &[], &BTreeSet::new(), &visible);
        let bgra = win::render_offscreen_bgra(&vp, &marks).expect("4:3 month-end shop renders");
        let (_, footer_px) = alpha_in_region(&bgra, w, 0, 853, w, h);
        assert_eq!(
            footer_px, 0,
            "4:3 row 3 highlight frame must clip at scroll viewport and never bleed into outer rim / footer (y >= 853)"
        );
        let (_, menu_px) = alpha_in_region(&bgra, w, 0, 0, 230, h);
        assert_eq!(
            menu_px, 0,
            "4:3 reservation list must stay clear of left shop menu (x < 230)"
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_renders_done_row_greyout_and_strikethrough() {
        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let render_one = |item: ListItem| {
            win::render_offscreen_bgra(
                &vp,
                &[Mark::list(
                    (556.0, 184.0),
                    360.0,
                    "予約リスト",
                    Role::Recommend,
                    vec![item],
                )
                .with_anchor(crate::screen::Anchor::Top)],
            )
            .expect("single-row list renders")
        };

        let bgra_active = render_one(
            ListItem::new("ミドリの神名文字", Role::Recommend)
                .with_icon("item_icon_material_exskill_hyakkiyako_3")
                .with_coin_icon("item_icon_raidcoin")
                .with_detail("あと5回"),
        );
        let bgra_done = render_one(
            ListItem::new("ミドリの神名文字", Role::Good)
                .with_icon("item_icon_material_exskill_hyakkiyako_3")
                .with_coin_icon("item_icon_raidcoin")
                .with_detail("済")
                .with_done(true),
        );

        let max_luma = |buf: &[u8]| -> u8 {
            let mut max_v = 0u8;
            for y in 222..244 {
                for x in 605..740 {
                    let i = ((y * 1920 + x) * 4) as usize;
                    max_v = max_v.max(buf[i]).max(buf[i + 1]).max(buf[i + 2]);
                }
            }
            max_v
        };
        let active_max = max_luma(&bgra_active);
        let done_max = max_luma(&bgra_done);
        assert!(
            active_max > 220 && done_max < 175 && done_max > 90,
            "done label is visibly greyed out while remaining legible (active_max={active_max}, done_max={done_max})"
        );
    }

    #[cfg(windows)]
    #[test]
    fn direct2d_offscreen_renders_multi_coin_icons_and_handles_unresolved_cleanly() {
        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let list_mark = Mark::list(
            (556.0, 184.0),
            360.0,
            "予約リスト",
            Role::Recommend,
            vec![
                ListItem::new(
                    "最上級戦術教育BD（ヴァルキューレ警察学校・非常に長い名前テスト）",
                    Role::Urgent,
                )
                .with_icon("item_icon_material_exskill_hyakkiyako_3")
                .with_coin_icon("item_icon_raidcoin")
                .with_detail("あと10回"),
                ListItem::new("最上級戦術教育BD（百鬼夜行）", Role::Urgent)
                    .with_icon("item_icon_material_exskill_hyakkiyako_3")
                    .with_coin_icon("item_icon_raidcoin_high")
                    .with_detail("あと2回"),
                ListItem::new("未解決コインテスト", Role::Recommend)
                    .with_coin_icon("nonexistent_coin_icon_name")
                    .with_detail("あと1回"),
                ListItem::new("ミドリの神名文字", Role::Good)
                    .with_icon("item_icon_material_exskill_hyakkiyako_3")
                    .with_coin_icon("item_icon_raidcoin")
                    .with_detail("済")
                    .with_done(true),
                ListItem::new("アズサの神名文字", Role::Good)
                    .with_icon("item_icon_material_exskill_hyakkiyako_3")
                    .with_coin_icon("item_icon_raidcoin_high")
                    .with_detail("済")
                    .with_done(true),
            ],
        )
        .with_anchor(crate::screen::Anchor::Top);

        let bgra = win::render_offscreen_bgra(&vp, &[list_mark])
            .expect("multi-coin + unresolved + done list renders without panic");

        let count_colored = |y0: u32, y1: u32| -> (usize, usize) {
            let (mut gold, mut purple) = (0usize, 0usize);
            for y in y0..y1 {
                for x in 818..852 {
                    let i = ((y * 1920 + x) * 4) as usize;
                    let (b, g, r) = (bgra[i], bgra[i + 1], bgra[i + 2]);
                    if r > b.saturating_add(40) && g > b.saturating_add(20) {
                        gold += 1;
                    }
                    if b > g.saturating_add(25) && r > g.saturating_add(10) {
                        purple += 1;
                    }
                }
            }
            (gold, purple)
        };
        let (row0_gold, row0_purple) = count_colored(220, 246);
        let (row1_gold, row1_purple) = count_colored(250, 276);
        let (row2_gold, row2_purple) = count_colored(280, 306);
        let (row3_gold, row3_purple) = count_colored(310, 336);
        let (row4_gold, row4_purple) = count_colored(340, 366);
        assert!(
            row0_gold > 60 && row0_purple < 10,
            "row 0 renders normal gold raid coin (gold={row0_gold}, purple={row0_purple})"
        );
        assert!(
            row1_purple > 60 && row1_gold < 20,
            "row 1 renders rare purple raid coin (gold={row1_gold}, purple={row1_purple})"
        );
        assert!(
            row2_gold == 0 && row2_purple == 0,
            "row 2 unresolved coin icon draws no bogus coin pixels (gold={row2_gold}, purple={row2_purple})"
        );
        assert!(
            row3_gold > 40 && row3_purple < 10,
            "row 3 done item still shows normal gold raid coin (gold={row3_gold}, purple={row3_purple})"
        );
        assert!(
            row4_purple > 40 && row4_gold < 20,
            "row 4 done item still shows rare purple raid coin (gold={row4_gold}, purple={row4_purple})"
        );
    }

    #[cfg(windows)]
    #[test]
    fn benchmark_eight_mark_gpu_direct2d_render_and_present_latency() {
        const ITERATIONS: u32 = 60;
        let win = win::OverlayWindow::create().expect("benchmark overlay HWND creates");
        let mut pipe = win::DirectCompositionPipeline::new(win.hwnd(), 1920, 1080)
            .expect("benchmark DirectComposition pipeline creates");
        let marks = sample_eight_marks();

        // Warm up shader pipelines, DirectWrite glyph cache, and icon bitmap cache.
        for _ in 0..5 {
            pipe.render_and_present(&marks)
                .expect("warmup render + Present succeeds");
        }

        let started = Instant::now();
        for _ in 0..ITERATIONS {
            pipe.render_and_present(&marks)
                .expect("measured render + Present succeeds");
        }
        let elapsed = started.elapsed();
        let ms_per_frame = elapsed.as_secs_f64() * 1000.0 / f64::from(ITERATIONS);
        eprintln!(
            "[overlay-bench] 8-mark 1920x1080 Direct2D+DWrite+DXGI Present: {ms_per_frame:.3} ms/frame ({ITERATIONS} frames in {:.2} ms)",
            elapsed.as_secs_f64() * 1000.0
        );
        assert!(
            ms_per_frame < 16.6,
            "8-mark GPU Direct2D frame render + Present should stay comfortably under 60fps budget (16.6 ms), got {ms_per_frame:.3} ms/frame"
        );
    }

    #[cfg(windows)]
    struct ClickThroughBackdrop {
        hwnd: isize,
        tx_query: Option<std::sync::mpsc::Sender<(i32, i32)>>,
        rx_hit: std::sync::mpsc::Receiver<isize>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg(windows)]
    impl ClickThroughBackdrop {
        fn query_point(&self, pt: (i32, i32)) -> isize {
            self.tx_query
                .as_ref()
                .expect("backdrop channel open")
                .send(pt)
                .expect("send WindowFromPoint query");
            self.rx_hit.recv().expect("receive WindowFromPoint result")
        }
    }

    #[cfg(windows)]
    impl Drop for ClickThroughBackdrop {
        fn drop(&mut self) {
            self.tx_query = None;
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[cfg(windows)]
    fn spawn_clickthrough_backdrop(placement: OverlayPlacement) -> ClickThroughBackdrop {
        use std::ptr::{null, null_mut};
        use std::sync::mpsc;
        use std::thread;
        use windows_sys::Win32::{
            Foundation::{HWND as SYS_HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
                WindowsAndMessaging::{
                    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                    DispatchMessageW, HWND_TOPMOST, MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW,
                    RegisterClassExW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos,
                    TranslateMessage, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE,
                    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
                },
            },
        };

        unsafe extern "system" fn backdrop_wnd_proc(
            hwnd: SYS_HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if msg == WM_MOUSEACTIVATE {
                return MA_NOACTIVATE as LRESULT;
            }
            // SAFETY: Forwarding messages to Windows' default window procedure.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        let (tx_ready, rx_ready) = mpsc::channel::<isize>();
        let (tx_query, rx_query) = mpsc::channel::<(i32, i32)>();
        let (tx_hit, rx_hit) = mpsc::channel::<isize>();
        let handle = thread::spawn(move || {
            let class_name: Vec<u16> = "AoiOverlayClickThroughBackdrop\0".encode_utf16().collect();
            // SAFETY: Temporary non-activating test window on its own thread to exercise
            // cross-thread / cross-process `WindowFromPoint` hit-testing.
            unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let hinst = GetModuleHandleW(null());
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(backdrop_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinst,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                    hIconSm: null_mut(),
                };
                let _ = RegisterClassExW(&raw const wc);
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class_name.as_ptr(),
                    null(),
                    WS_POPUP,
                    placement.x,
                    placement.y,
                    placement.width as i32,
                    placement.height as i32,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null(),
                );
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    placement.x,
                    placement.y,
                    placement.width as i32,
                    placement.height as i32,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = tx_ready.send(hwnd as isize);
                let mut msg = MSG::default();
                loop {
                    while PeekMessageW(&raw mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&raw const msg);
                        DispatchMessageW(&raw const msg);
                    }
                    match rx_query.try_recv() {
                        Ok((x, y)) => {
                            let hit = WindowFromPoint(POINT { x, y }) as isize;
                            let _ = tx_hit.send(hit);
                        }
                        Err(mpsc::TryRecvError::Disconnected) => break,
                        Err(mpsc::TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
                    }
                }
                let _ = DestroyWindow(hwnd);
            }
        });
        let bg_hwnd = rx_ready.recv().expect("backdrop window created");
        ClickThroughBackdrop {
            hwnd: bg_hwnd,
            tx_query: Some(tx_query),
            rx_hit,
            handle: Some(handle),
        }
    }

    #[cfg(windows)]
    #[test]
    fn overlay_window_passes_cross_thread_window_from_point_through() {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };

        // SAFETY: Physical-pixel coordinates match `OverlayWindow::create`.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }

        let placement = OverlayPlacement {
            x: 60,
            y: 60,
            width: 320,
            height: 200,
        };
        let probe_pt = (
            placement.x + (placement.width as i32) / 2,
            placement.y + (placement.height as i32) / 2,
        );
        let backdrop = spawn_clickthrough_backdrop(placement);
        assert_ne!(backdrop.hwnd, 0, "backdrop test HWND must be non-null");

        // Negative control: omitting WS_EX_LAYERED intercepts cross-thread WindowFromPoint
        // even when WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP and HTTRANSPARENT are set.
        let non_layered =
            win::create_non_layered_control(placement).expect("non-layered control window creates");
        let non_layered_hwnd = non_layered.hwnd().0 as isize;
        assert_eq!(
            backdrop.query_point(probe_pt),
            non_layered_hwnd,
            "omitting WS_EX_LAYERED intercepts cross-thread WindowFromPoint"
        );
        drop(non_layered);

        let mut win = win::OverlayWindow::create().expect("overlay window creates");
        let overlay_hwnd = win.hwnd().0 as isize;
        let mut pipe =
            win::DirectCompositionPipeline::new(win.hwnd(), placement.width, placement.height)
                .expect("DirectComposition pipeline initializes on layered overlay HWND");
        pipe.render_and_present(&[Mark::plate(
            (960.0, 540.0),
            64.0,
            Align::Center,
            Role::Recommend,
            "HUD",
        )])
        .expect("render and present succeeds");
        win.show_at(placement);
        win.pump_messages();

        let hit = backdrop.query_point(probe_pt);
        assert_ne!(
            hit, overlay_hwnd,
            "click-through overlay HWND must never intercept cross-thread WindowFromPoint"
        );
        assert_eq!(
            hit, backdrop.hwnd,
            "WindowFromPoint passes directly through the DirectComposition overlay to the underlying window"
        );

        win.hide();
        drop(pipe);
        drop(win);
        drop(backdrop);
    }

    #[test]
    fn stock_table_layout_keeps_icons_tiers_and_pairs_non_overlapping_across_resolutions() {
        for (w, h) in [
            (1280u32, 720u32),
            (1600, 900),
            (1920, 1080),
            (2354, 1324),
            (2560, 1440),
            (1600, 1200),
            (2560, 1080),
        ] {
            let vp = Viewport::new(w, h).expect("valid viewport");
            let (left, bottom) = vp.point((991.5, 398.5), crate::screen::Anchor::Middle);
            for (row_count, col_count, ref_w) in
                [(4usize, 4usize, 592.0), (5, 4, 592.0), (2, 3, 336.0)]
            {
                let width = ref_w * vp.scale;
                let layout = compute_stock_table_layout(StockTableMetrics {
                    left,
                    bottom,
                    width,
                    row_count,
                    col_count,
                    scale: vp.scale,
                })
                .expect("valid stock table layout");
                assert_eq!(layout.rows.len(), row_count);
                assert!(
                    (layout.top + layout.height - bottom).abs() < 0.05,
                    "{w}x{h} bottom anchor matches"
                );
                assert!(
                    layout.accent_bar.2 < layout.rows[0].icon_box.0,
                    "{w}x{h} accent bar stays left of icon column"
                );
                for (ri, row) in layout.rows.iter().enumerate() {
                    assert_eq!(row.tiers.len(), col_count);
                    // Check oopart (146x116) and square emblem (128x128) aspect ratio preservation.
                    for (bw, bh) in [(146u32, 116u32), (128, 128)] {
                        let (il, it, ir, ib) = fit_aspect_rect(row.icon_box, bw, bh);
                        let expected = bw as f32 / bh as f32;
                        let actual = (ir - il) / (ib - it);
                        assert!(
                            (actual - expected).abs() < 0.02,
                            "{w}x{h} row {ri} icon {bw}x{bh} aspect ratio distorted: {actual} vs {expected}"
                        );
                    }
                    assert!(
                        row.icon_box.2 < row.tiers[0].rect.0,
                        "{w}x{h} row {ri} icon never overlaps tier 0"
                    );
                    for t in 0..col_count {
                        let cell = row.tiers[t];
                        assert!(cell.rect.2 <= layout.left + layout.width);
                        if t > 0 {
                            assert!(
                                row.tiers[t - 1].rect.2 < cell.rect.0,
                                "{w}x{h} tier {} and {t} must not overlap",
                                t - 1
                            );
                        }
                        // Paired left / slash / right slots must stay strictly disjoint inside cell.
                        assert!(cell.pair_left.0 >= cell.rect.0);
                        assert!(cell.pair_left.0 + cell.pair_left.1 <= cell.pair_slash.0 + 0.05);
                        assert!(cell.pair_slash.0 + cell.pair_slash.1 <= cell.pair_right.0 + 0.05);
                        assert!(cell.pair_right.0 + cell.pair_right.1 <= cell.rect.2 + 0.05);
                    }
                }
            }
        }
        assert_eq!(
            compute_stock_table_layout(StockTableMetrics {
                left: 0.0,
                bottom: 100.0,
                width: 500.0,
                row_count: 0,
                col_count: 4,
                scale: 1.0,
            }),
            None
        );
        assert_eq!(
            compute_stock_table_layout(StockTableMetrics {
                left: 0.0,
                bottom: 100.0,
                width: 500.0,
                row_count: 2,
                col_count: 0,
                scale: 1.0,
            }),
            None
        );
    }

    #[test]
    fn compute_count_grid_layout_anchors_bottom_right_and_separates_columns_and_groups() {
        for (w, h) in [(1280u32, 720u32), (1920, 1080), (2354, 1324), (1600, 1200)] {
            let vp = Viewport::new(w, h).expect("valid viewport");
            let (rx, by) = vp.point((992.0, 818.0), crate::screen::Anchor::Middle);
            for col_count in [1usize, 2] {
                let layout = compute_count_grid_layout(CountGridMetrics {
                    right: rx,
                    bottom: by,
                    col_count,
                    row_count: 9,
                    has_header: true,
                    group_size: 3,
                    scale: vp.scale,
                })
                .expect("valid count grid layout");
                assert!((layout.left + layout.width - rx).abs() < 0.05);
                assert!((layout.top + layout.height - by).abs() < 0.05);
                assert_eq!(layout.cells.len(), col_count);
                assert_eq!(layout.col_dividers_x.len(), col_count - 1);
                assert_eq!(layout.group_dividers_y.len(), 2);
                for c in 0..col_count {
                    assert_eq!(layout.cells[c].len(), 9);
                    for r in 0..9 {
                        let cell = layout.cells[c][r];
                        assert!(cell.icon_box.2 < cell.text_x);
                        assert!(cell.text_x + cell.text_w <= layout.left + layout.width);
                        if r > 0 {
                            let prev = layout.cells[c][r - 1];
                            assert!(prev.row_top + prev.row_h < cell.row_top);
                        }
                    }
                    if c > 0 {
                        assert!(
                            layout.cells[c - 1][0].text_x + layout.cells[c - 1][0].text_w
                                < layout.cells[c][0].icon_box.0,
                            "{w}x{h} col {} and {c} must not overlap",
                            c - 1
                        );
                    }
                }
            }
        }
        assert_eq!(
            compute_count_grid_layout(CountGridMetrics {
                right: 992.0,
                bottom: 818.0,
                col_count: 0,
                row_count: 9,
                has_header: true,
                group_size: 3,
                scale: 1.0,
            }),
            None
        );
        assert_eq!(
            compute_count_grid_layout(CountGridMetrics {
                right: 992.0,
                bottom: 818.0,
                col_count: 1,
                row_count: 0,
                has_header: true,
                group_size: 3,
                scale: 1.0,
            }),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn offscreen_count_grid_renders_visible_pixels_within_bottom_right_bounds() {
        use crate::guide::{CountColumn, CountEntry, Role, StockValue};

        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let make_col = |header: &str, count: usize| CountColumn {
            header: Some(header.to_owned()),
            entries: (0..count)
                .map(|i| {
                    Some(CountEntry {
                        icon: Some("equipment_icon_hat_tier10".to_owned()),
                        value: StockValue {
                            text: format!("{}.5", i * 2),
                            role: match i % 3 {
                                0 => Role::Urgent,
                                1 => Role::Warn,
                                _ => Role::Good,
                            },
                            unread: false,
                        },
                    })
                })
                .collect(),
        };
        let mark = Mark::count_grid(
            (992.0, 818.0),
            Role::Recommend,
            3,
            vec![make_col("T10 個分", 9), make_col("T11 個分", 6)],
        )
        .with_anchor(crate::screen::Anchor::Middle);
        let bgra = win::render_offscreen_bgra(&vp, &[mark]).expect("CountGrid renders offscreen");
        let mut inside_lit = 0usize;
        let mut below_bar_lit = 0usize;
        let mut stage_list_lit = 0usize;
        for y in 0..1080u32 {
            for x in 0..1920u32 {
                let a = bgra[((y * 1920 + x) * 4 + 3) as usize];
                if a > 16 {
                    if (790..=1000).contains(&x) && (515..=825).contains(&y) {
                        inside_lit += 1;
                    }
                    if y >= 826 {
                        below_bar_lit += 1;
                    }
                    if x >= 1002 {
                        stage_list_lit += 1;
                    }
                }
            }
        }
        assert!(inside_lit > 20_000, "CountGrid must draw visible pixels");
        assert_eq!(
            below_bar_lit, 0,
            "CountGrid must never bleed into bottom bar / 一括掃討 (y >= 826)"
        );
        assert_eq!(
            stage_list_lit, 0,
            "CountGrid must never bleed into stage list (x >= 1002)"
        );
    }

    #[test]
    fn compute_student_grid_layout_anchors_bottom_left_and_separates_tiles_and_slots() {
        for (w, h) in [(1280u32, 720u32), (1920, 1080), (2354, 1324), (1600, 1200)] {
            let vp = Viewport::new(w, h).expect("valid viewport");
            let (lx, by) = vp.point((148.0, 818.0), crate::screen::Anchor::Middle);
            for (cols, count) in [(1usize, 1usize), (5, 15), (7, 21)] {
                let layout = compute_student_grid_layout(StudentGridMetrics {
                    left: lx,
                    bottom: by,
                    col_count: cols,
                    tile_count: count,
                    has_header: true,
                    scale: vp.scale,
                })
                .expect("valid student grid layout");
                assert!((layout.left - lx).abs() < 0.05);
                assert!((layout.top + layout.height - by).abs() < 0.05);
                assert_eq!(layout.tiles.len(), count);
                for (i, tile) in layout.tiles.iter().enumerate() {
                    assert!(
                        tile.icon_box.3 < tile.count_rect.1,
                        "{w}x{h} icon must stay above star/count strip"
                    );
                    assert!(
                        tile.star_center.0 + tile.star_size * 0.5 < tile.count_rect.0,
                        "{w}x{h} star badge must stay left of eleph count"
                    );
                    assert!(
                        tile.count_rect.2 <= tile.rect.2,
                        "{w}x{h} count rect must stay inside tile"
                    );
                    let r = i / cols;
                    let c = i % cols;
                    if c > 0 {
                        assert!(layout.tiles[i - 1].rect.2 < tile.rect.0);
                    }
                    if r > 0 {
                        assert!(layout.tiles[i - cols].rect.3 < tile.rect.1);
                    }
                }
            }
        }
        assert_eq!(
            compute_student_grid_layout(StudentGridMetrics {
                left: 148.0,
                bottom: 818.0,
                col_count: 0,
                tile_count: 5,
                has_header: true,
                scale: 1.0,
            }),
            None
        );
        assert_eq!(
            compute_student_grid_layout(StudentGridMetrics {
                left: 148.0,
                bottom: 818.0,
                col_count: 7,
                tile_count: 0,
                has_header: true,
                scale: 1.0,
            }),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn offscreen_student_grid_renders_21_tiles_within_mission_left_card_bounds() {
        use crate::guide::{Role, StarBadge, StudentTile};

        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let tiles: Vec<StudentTile> = (0..21)
            .map(|i| StudentTile {
                icon: (i != 20).then(|| "item_icon_secretstone_aris".to_owned()),
                fallback_label: format!("生徒{i}"),
                star: match i % 4 {
                    0 => StarBadge::Student(3),
                    1 => StarBadge::Weapon(2),
                    2 => StarBadge::Weapon(4),
                    _ => StarBadge::Unknown,
                },
                count: if i % 4 == 3 {
                    "?".to_owned()
                } else {
                    format!("{}", 15 + i * 7)
                },
                count_unread: i % 4 == 3,
                done: i % 4 == 2,
            })
            .collect();
        for left in [148.0f32, 204.0] {
            let mark = Mark::student_grid(
                (left, 818.0),
                "任務 Hard 予約",
                Some("ほか 3 名".to_owned()),
                Role::Recommend,
                7,
                tiles.clone(),
            )
            .with_anchor(crate::screen::Anchor::Middle);
            let bgra =
                win::render_offscreen_bgra(&vp, &[mark]).expect("StudentGrid renders offscreen");
            let mut inside_lit = 0usize;
            let mut below_bar_lit = 0usize;
            let mut into_campaign_lit = 0usize;
            let mut into_equip_lit = 0usize;
            for y in 0..1080u32 {
                for x in 0..1920u32 {
                    let a = bgra[((y * 1920 + x) * 4 + 3) as usize];
                    if a > 16 {
                        if (140..=802).contains(&x) && (510..=825).contains(&y) {
                            inside_lit += 1;
                        }
                        if y >= 826 {
                            below_bar_lit += 1;
                        }
                        if y <= 496 {
                            into_campaign_lit += 1;
                        }
                        if x >= 806 {
                            into_equip_lit += 1;
                        }
                    }
                }
            }
            assert!(
                inside_lit > 80_000,
                "left={left}: StudentGrid must draw visible pixels"
            );
            assert_eq!(
                below_bar_lit, 0,
                "left={left}: StudentGrid must never bleed into bottom bar (y >= 826)"
            );
            assert_eq!(
                into_campaign_lit, 0,
                "left={left}: StudentGrid must never bleed into campaign banner (y <= 496)"
            );
            assert_eq!(
                into_equip_lit, 0,
                "left={left}: StudentGrid must never bleed into Area 31 2-col equipment grid (x >= 806)"
            );
        }
    }

    #[test]
    fn compute_eleph_badge_layout_centers_pill_separates_star_and_count_and_clamps_to_card() {
        assert!(
            compute_eleph_badge_layout(ElephBadgeMetrics {
                cx: 1000.0,
                cy: 300.0,
                max_width: 0.0,
                text_w: 30.0,
                scale: 1.0,
            })
            .is_none()
        );
        let normal = compute_eleph_badge_layout(ElephBadgeMetrics {
            cx: 1045.0,
            cy: 286.0,
            max_width: 202.0,
            text_w: 36.0,
            scale: 1.0,
        })
        .expect("valid layout");
        assert!((normal.left + normal.width * 0.5 - 1045.0).abs() < 0.01);
        assert!((normal.top + normal.height * 0.5 - 286.0).abs() < 0.01);
        assert!(normal.width <= 202.0);
        assert!(
            normal.star_center.0 + normal.star_size * 0.5 < normal.count_rect.0,
            "star badge and count text must never overlap"
        );
        assert!(normal.count_rect.2 <= normal.left + normal.width);

        // Extremely long count clamps strictly inside `max_width`.
        let clamped = compute_eleph_badge_layout(ElephBadgeMetrics {
            cx: 700.0,
            cy: 200.0,
            max_width: 110.0,
            text_w: 180.0,
            scale: 0.667,
        })
        .expect("clamped layout");
        assert!((clamped.width - 110.0).abs() < 0.01);
        assert!(clamped.star_center.0 + clamped.star_size * 0.5 < clamped.count_rect.0);
    }

    #[cfg(windows)]
    #[test]
    fn offscreen_eleph_badge_renders_inside_bounds_for_all_star_variants() {
        use crate::guide::StarBadge;

        let vp = Viewport::new(1920, 1080).expect("1080p viewport");
        let marks = vec![
            Mark::eleph_badge(
                (1045.0, 286.0),
                200.0,
                StarBadge::Student(3),
                "0",
                false,
                false,
            )
            .with_anchor(crate::screen::Anchor::Top),
            Mark::eleph_badge(
                (1270.0, 286.0),
                200.0,
                StarBadge::Weapon(2),
                "1,234",
                false,
                false,
            )
            .with_anchor(crate::screen::Anchor::Top),
            Mark::eleph_badge(
                (1495.0, 286.0),
                200.0,
                StarBadge::Weapon(4),
                "148",
                false,
                true,
            )
            .with_anchor(crate::screen::Anchor::Top),
            Mark::eleph_badge((1720.0, 286.0), 200.0, StarBadge::Unknown, "?", true, false)
                .with_anchor(crate::screen::Anchor::Top),
        ];
        let bgra = win::render_offscreen_bgra(&vp, &marks).expect("ElephBadge renders offscreen");
        for cx in [1045u32, 1270, 1495, 1720] {
            let lit = (268u32..=304)
                .flat_map(|y| ((cx - 95)..=(cx + 95)).map(move |x| (x, y)))
                .filter(|&(x, y)| bgra[((y * 1920 + x) * 4 + 3) as usize] > 16)
                .count();
            assert!(
                lit > 800,
                "ElephBadge centered at x={cx} must draw visible pixels, got {lit}"
            );
        }
        // Nothing leaks above y = 264 or below y = 308.
        let leaked = (0..1080u32)
            .filter(|&y| !(264..=308).contains(&y))
            .flat_map(|y| (900..1900u32).map(move |x| (x, y)))
            .filter(|&(x, y)| bgra[((y * 1920 + x) * 4 + 3) as usize] > 16)
            .count();
        assert_eq!(leaked, 0, "ElephBadge must stay strictly inside its band");
    }
}
