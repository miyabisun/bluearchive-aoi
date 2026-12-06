//! Shared live observation state, overlay composition hook, and on-demand screenshot capture
//! for the running Aoi app.
//!
//! The 60fps watch loop updates only lightweight metadata in `LiveObservation` without
//! copying frame buffers or encoding images. When an MCP tool requests a screenshot, this
//! module reads back the latest GPU-resident (or CPU/phone/cast) frame on demand, optionally
//! invokes a registered `OverlayCompositor`, encodes PNG/JPEG, and drops temporary buffers
//! immediately.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use image::{
    ImageFormat, RgbImage,
    codecs::jpeg::JpegEncoder,
    imageops::{self, FilterType},
};
use serde_json::{Value, json};

use crate::watch::{Place, Screen, Status};

/// Active input source supplying Blue Archive frames to Aoi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    Window,
    Phone,
    Cast,
}

impl CaptureSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Phone => "phone",
            Self::Cast => "cast",
        }
    }
}

/// Capture backend currently producing game frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    Gpu,
    Cpu,
}

impl CaptureBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
        }
    }
}

/// Physical-pixel client rectangle and foreground state of the PC game window,
/// shared with MCP observers and Aoi's transparent overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowRect {
    pub origin: (i32, i32),
    pub size: (u32, u32),
    pub in_front: bool,
}

/// Captured game window geometry and frame-cadence metadata.
#[derive(Debug, Clone, Default)]
pub struct GameWindowState {
    pub found: bool,
    pub source: Option<CaptureSource>,
    pub hwnd: Option<isize>,
    pub origin: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    pub in_front: bool,
    pub backend: Option<CaptureBackend>,
    pub last_frame_epoch_ms: Option<u64>,
    pub last_frame_at: Option<Instant>,
    pub frame_count: u64,
    pub changed_frame_count: u64,
}

impl GameWindowState {
    /// Returns the desktop client rectangle when capturing a PC window with known geometry.
    pub fn rect(&self) -> Option<WindowRect> {
        if !self.found || self.source != Some(CaptureSource::Window) {
            return None;
        }
        Some(WindowRect {
            origin: self.origin?,
            size: self.size?,
            in_front: self.in_front,
        })
    }
}

/// Lightweight counts of the data currently accumulated in Aoi's snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DataCounts {
    pub items: usize,
    pub equipment: usize,
    pub shops: usize,
    pub students: usize,
    pub credits: Option<u64>,
}

/// Diagnostic snapshot of the latest screen recognition pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognitionDiagnostics {
    pub last_read_kind: &'static str,
    pub last_list_cells: Option<usize>,
    pub last_list_identified: Option<usize>,
    pub last_list_counted: Option<usize>,
    pub last_student_id: Option<i64>,
    pub last_shop_name: Option<&'static str>,
    pub last_shop_offers: Option<usize>,
    pub capture_error: Option<String>,
}

impl Default for RecognitionDiagnostics {
    fn default() -> Self {
        Self {
            last_read_kind: "none",
            last_list_cells: None,
            last_list_identified: None,
            last_list_counted: None,
            last_student_id: None,
            last_shop_name: None,
            last_shop_offers: None,
            capture_error: None,
        }
    }
}

/// Lightweight metadata reported by capture callbacks on each arrived frame.
#[derive(Debug, Clone, Copy)]
pub struct FrameMeta {
    pub source: CaptureSource,
    pub origin: Option<(i32, i32)>,
    pub size: (u32, u32),
    pub in_front: bool,
    pub backend: CaptureBackend,
    pub frame_changed: bool,
    pub now: Instant,
}

/// Shared runtime observation snapshot updated by `watch`, `app`, and `ui`, read by MCP tools.
#[derive(Debug, Clone)]
pub struct LiveObservation {
    pub status: Status,
    pub paused: bool,
    pub place: Option<Place>,
    pub screen: Option<Screen>,
    pub window: GameWindowState,
    pub counts: DataCounts,
    pub diagnostics: RecognitionDiagnostics,
    pub aoi_window_hwnd: Option<isize>,
}

impl Default for LiveObservation {
    fn default() -> Self {
        Self {
            status: Status::NoGame,
            paused: false,
            place: None,
            screen: None,
            window: GameWindowState::default(),
            counts: DataCounts::default(),
            diagnostics: RecognitionDiagnostics::default(),
            aoi_window_hwnd: None,
        }
    }
}

/// Injectable game frame provider for live capture and test harnesses.
pub trait FrameSource: Send + Sync {
    fn capture_game(&self) -> Result<Option<RgbImage>, String>;
    fn has_frame(&self) -> bool;
}

/// Failure modes when capturing Aoi's own GPUI window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowCaptureError {
    Unavailable(String),
    Unsupported(String),
    Failed(String),
}

impl WindowCaptureError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "window_unavailable",
            Self::Unsupported(_) => "unsupported_platform",
            Self::Failed(_) => "window_capture_failed",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unavailable(msg) | Self::Unsupported(msg) | Self::Failed(msg) => msg,
        }
    }
}

/// Injectable Aoi window capturer for tests and platform abstraction.
pub trait WindowSource: Send + Sync {
    fn capture_window(&self, hwnd: Option<isize>) -> Result<RgbImage, WindowCaptureError>;
}

/// Result of compositing Aoi's overlay onto a captured game frame.
pub struct OverlayComposition {
    pub image: RgbImage,
    pub overlay_active: bool,
    pub overlay_meta: Option<Value>,
}

/// Extension hook for compositing Aoi's live overlay onto `"overlay"` screenshots.
pub trait OverlayCompositor: Send + Sync {
    /// Returns whether the overlay currently has active content to composite.
    fn is_active(&self) -> bool;

    /// Composites the current overlay over `base` without mutating `base`.
    fn composite(&self, base: &RgbImage, obs: &LiveObservation) -> OverlayComposition;
}

/// Thread-safe handle shared between `watch`, `app`, `ui`, and the local HTTP MCP server.
#[derive(Clone, Default)]
pub struct LiveState {
    observation: Arc<Mutex<LiveObservation>>,
    frame_source: Arc<Mutex<Option<Arc<dyn FrameSource>>>>,
    overlay_compositor: Arc<Mutex<Option<Arc<dyn OverlayCompositor>>>>,
    custom_window: Option<Arc<dyn WindowSource>>,
}

impl LiveState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a game frame provider (builder style, useful in tests).
    #[must_use]
    pub fn with_frame_source(self, source: Arc<dyn FrameSource>) -> Self {
        self.set_frame_source(Some(source));
        self
    }

    /// Replaces or clears the active game frame provider.
    pub fn set_frame_source(&self, source: Option<Arc<dyn FrameSource>>) {
        *self
            .frame_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = source;
    }

    /// Overrides the Aoi window capturer (used by tests to simulate `"window"` screenshots).
    #[must_use]
    pub fn with_window_source(mut self, source: Arc<dyn WindowSource>) -> Self {
        self.custom_window = Some(source);
        self
    }

    /// Attaches an overlay compositor hook (builder style, useful in tests).
    #[must_use]
    pub fn with_overlay_compositor(self, compositor: Arc<dyn OverlayCompositor>) -> Self {
        self.set_overlay_compositor(Some(compositor));
        self
    }

    /// Installs or clears the runtime overlay compositor hook for `"overlay"` screenshots.
    pub fn set_overlay_compositor(&self, compositor: Option<Arc<dyn OverlayCompositor>>) {
        *self
            .overlay_compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = compositor;
    }

    /// Returns whether a registered overlay compositor currently reports active content.
    pub fn overlay_active(&self) -> bool {
        let compositor = self
            .overlay_compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        compositor.is_some_and(|c| c.is_active())
    }

    /// Composites the active overlay onto `base`. When no compositor is registered, returns
    /// `base` unchanged without cloning and sets `overlay_active` to `false`.
    pub fn composite_overlay(&self, base: RgbImage, obs: &LiveObservation) -> OverlayComposition {
        let compositor = self
            .overlay_compositor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match compositor {
            Some(c) => {
                let composed = c.composite(&base, obs);
                drop(base);
                composed
            }
            None => OverlayComposition {
                image: base,
                overlay_active: false,
                overlay_meta: None,
            },
        }
    }

    /// Returns a cloned snapshot of the current observation metadata.
    pub fn snapshot(&self) -> LiveObservation {
        self.observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns the desktop client rectangle of the PC game window when available.
    pub fn window_rect(&self) -> Option<WindowRect> {
        self.observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .window
            .rect()
    }

    /// Mutates the shared observation under its lock.
    pub fn update(&self, f: impl FnOnce(&mut LiveObservation)) {
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f(&mut obs);
    }

    /// Records the native `HWND` of Aoi's GPUI window while open, or `None` when closed.
    pub fn set_aoi_window_hwnd(&self, hwnd: Option<isize>) {
        self.update(|obs| obs.aoi_window_hwnd = hwnd);
    }

    /// Updates watcher status and derived paused/screen flags.
    pub fn set_status(&self, status: Status) {
        self.update(|obs| {
            obs.paused = matches!(status, Status::Paused);
            match &status {
                Status::Reading { list, .. } => obs.screen = Some(*list),
                Status::Failed { message } => {
                    obs.screen = None;
                    obs.diagnostics.capture_error = Some(message.clone());
                }
                Status::NoGame
                | Status::NoSource
                | Status::OtherScreen
                | Status::Paused
                | Status::TooSmall => obs.screen = None,
            }
            obs.status = status;
        });
    }

    /// Updates the recognized `Place` (shop, screen title, or schedule school).
    pub fn set_place(&self, place: Option<Place>) {
        self.update(|obs| obs.place = place);
    }

    /// Updates paused state immediately when toggled from the UI.
    pub fn set_paused(&self, paused: bool) {
        self.update(|obs| {
            obs.paused = paused;
            if paused {
                obs.status = Status::Paused;
                obs.screen = None;
            } else if matches!(obs.status, Status::Paused) {
                obs.status = if obs.window.found {
                    Status::OtherScreen
                } else {
                    Status::NoGame
                };
            }
        });
    }

    /// Updates accumulated item/equipment/shop/student/credit counts from `Snapshot`.
    pub fn set_counts(&self, counts: DataCounts) {
        self.update(|obs| obs.counts = counts);
    }

    /// Records the native `HWND` of the captured Windows game window, or `None` when absent.
    pub fn set_game_window_hwnd(&self, hwnd: Option<isize>) {
        self.update(|obs| obs.window.hwnd = hwnd);
    }

    /// Records that a capture source became active (optionally with initial window geometry).
    pub fn note_source_found(
        &self,
        source: CaptureSource,
        origin: Option<(i32, i32)>,
        size: Option<(u32, u32)>,
        in_front: bool,
    ) {
        self.update(|obs| {
            obs.window.found = true;
            obs.window.source = Some(source);
            if source != CaptureSource::Window {
                obs.window.hwnd = None;
            }
            obs.window.origin = origin;
            if size.is_some() {
                obs.window.size = size;
            }
            obs.window.in_front = in_front;
            obs.diagnostics.capture_error = None;
        });
    }

    /// Refreshes PC window geometry while the session is alive (e.g. while paused).
    pub fn note_window_geometry(
        &self,
        origin: Option<(i32, i32)>,
        size: Option<(u32, u32)>,
        in_front: bool,
    ) {
        self.update(|obs| {
            if obs.window.source == Some(CaptureSource::Window) {
                obs.window.found = true;
                obs.window.origin = origin;
                if size.is_some() {
                    obs.window.size = size;
                }
                obs.window.in_front = in_front;
            }
        });
    }

    /// Records that `source` disconnected or closed. Leaves another active source intact.
    pub fn note_source_gone(&self, source: CaptureSource) {
        self.update(|obs| {
            if obs.window.source != Some(source) {
                return;
            }
            obs.window.found = false;
            obs.window.source = None;
            obs.window.hwnd = None;
            obs.window.origin = None;
            obs.window.size = None;
            obs.window.in_front = false;
            obs.window.backend = None;
            obs.screen = None;
            obs.place = None;
            obs.diagnostics.capture_error = None;
            if !obs.paused {
                obs.status = Status::NoGame;
            }
        });
    }

    /// Records or clears a capture error reported by the window watcher.
    pub fn note_capture_error(&self, error: Option<String>) {
        self.update(|obs| obs.diagnostics.capture_error = error);
    }

    /// Records lightweight metadata from one captured frame with zero heap allocations.
    pub fn record_frame(&self, meta: FrameMeta) {
        let epoch_ms = now_epoch_ms();
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        obs.window.found = true;
        obs.window.source = Some(meta.source);
        obs.window.origin = meta.origin;
        obs.window.size = Some(meta.size);
        obs.window.in_front = meta.in_front;
        obs.window.backend = Some(meta.backend);
        obs.window.last_frame_epoch_ms = Some(epoch_ms);
        obs.window.last_frame_at = Some(meta.now);
        obs.window.frame_count = obs.window.frame_count.saturating_add(1);
        if meta.frame_changed {
            obs.window.changed_frame_count = obs.window.changed_frame_count.saturating_add(1);
        }
        obs.diagnostics.capture_error = None;
    }

    /// Increments the changed-frame counter when the reader's GPU diff detects a pixel change.
    pub fn record_changed_frame(&self) {
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        obs.window.changed_frame_count = obs.window.changed_frame_count.saturating_add(1);
    }

    /// Records recognition output and diagnostics from one reader pass.
    pub fn record_reading(
        &self,
        screen: Option<Screen>,
        place: Option<Place>,
        mut diagnostics: RecognitionDiagnostics,
    ) {
        let mut obs = self
            .observation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        obs.screen = screen;
        if place.is_some() || screen.is_none() {
            obs.place = place;
        }
        diagnostics.capture_error = obs.diagnostics.capture_error.take();
        obs.diagnostics = diagnostics;
    }

    /// Returns whether a game frame is currently available for on-demand readback without
    /// triggering any GPU readback.
    pub fn has_game_frame(&self) -> bool {
        let source = self
            .frame_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        source.is_some_and(|src| src.has_frame())
    }

    /// Reads back the latest game frame on demand (GPU VRAM or CPU/phone/cast).
    pub fn capture_game_frame(&self) -> Result<Option<RgbImage>, String> {
        let source = self
            .frame_source
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match source {
            Some(src) => src.capture_game(),
            None => Ok(None),
        }
    }

    /// Captures Aoi's own GPUI window as an `RgbImage`.
    pub fn capture_aoi_window(&self) -> Result<RgbImage, WindowCaptureError> {
        let hwnd = self.snapshot().aoi_window_hwnd;
        if let Some(custom) = &self.custom_window {
            return custom.capture_window(hwnd);
        }
        platform_window::capture_window(hwnd)
    }

    /// Serializes the current live observation into a structured JSON object for MCP tools.
    pub fn state_json(&self) -> Value {
        let obs = self.snapshot();
        let frame_available = self.has_game_frame();
        let overlay_active = self.overlay_active();
        let aoi_window_available = if self.custom_window.is_some() {
            true
        } else {
            platform_window::is_window_available(obs.aoi_window_hwnd)
        };
        observation_to_json(&obs, frame_available, overlay_active, aoi_window_available)
    }
}

/// Target surface to capture in `capture_screenshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotTarget {
    Game,
    Overlay,
    Window,
}

impl ScreenshotTarget {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "game" => Some(Self::Game),
            "overlay" => Some(Self::Overlay),
            "window" => Some(Self::Window),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Overlay => "overlay",
            Self::Window => "window",
        }
    }
}

/// Output encoding format for screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOutputFormat {
    Png,
    Jpeg,
}

impl ImageOutputFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "png" => Some(Self::Png),
            "jpeg" => Some(Self::Jpeg),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// Encoded image payload and dimensions.
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub format: ImageOutputFormat,
}

/// Optionally downscales `image` to `max_width` (preserving aspect ratio) and encodes it
/// to PNG or JPEG, releasing the uncompressed pixel buffer before returning.
pub fn encode_image(
    image: RgbImage,
    format: ImageOutputFormat,
    max_width: Option<u32>,
) -> Result<EncodedImage, String> {
    let (original_width, original_height) = image.dimensions();
    let image = match max_width {
        Some(limit) if original_width > limit && limit > 0 => {
            let new_height = ((u64::from(original_height) * u64::from(limit))
                / u64::from(original_width))
            .max(1) as u32;
            imageops::resize(&image, limit, new_height, FilterType::Triangle)
        }
        _ => image,
    };
    let (width, height) = image.dimensions();
    let mut bytes = Vec::new();
    match format {
        ImageOutputFormat::Png => {
            image
                .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
                .map_err(|err| format!("PNG エンコードに失敗しました: {err}"))?;
        }
        ImageOutputFormat::Jpeg => {
            let mut encoder = JpegEncoder::new_with_quality(&mut bytes, 85);
            encoder
                .encode(
                    image.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|err| format!("JPEG エンコードに失敗しました: {err}"))?;
        }
    }
    drop(image);
    Ok(EncodedImage {
        bytes,
        width,
        height,
        original_width,
        original_height,
        format,
    })
}

/// Default directory outside the repository for `"file"` screenshot outputs.
pub fn default_screenshot_dir() -> PathBuf {
    std::env::temp_dir().join("bluearchive-aoi-mcp")
}

/// Writes encoded screenshot bytes under `dir` using a fixed safe generated filename.
/// Caller-controlled path segments are never accepted, preventing path traversal.
pub fn save_temp_screenshot(
    dir: &Path,
    target: ScreenshotTarget,
    format: ImageOutputFormat,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    std::fs::create_dir_all(dir)
        .map_err(|err| format!("一時フォルダを作成できません ({}): {err}", dir.display()))?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = format!(
        "aoi-{}-{}-{}-{seq}.{}",
        target.as_str(),
        now_epoch_ms(),
        std::process::id(),
        format.extension()
    );
    let path = dir.join(filename);
    std::fs::write(&path, bytes).map_err(|err| {
        format!(
            "スクリーンショットを保存できません ({}): {err}",
            path.display()
        )
    })?;
    Ok(path)
}

/// Encodes `input` using standard RFC 4648 base64 (`+`, `/`, `=` padding).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Current wall-clock timestamp in milliseconds since Unix epoch.
pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Formats a `Status` variant into `(kind, optional_error_detail)`.
pub fn status_label(status: &Status) -> (&'static str, Option<&str>) {
    match status {
        Status::NoGame => ("no_game", None),
        Status::NoSource => ("no_source", None),
        Status::OtherScreen => ("other_screen", None),
        Status::Reading { .. } => ("reading", None),
        Status::Failed { message } => ("failed", Some(message.as_str())),
        Status::Paused => ("paused", None),
        Status::TooSmall => ("too_small", None),
    }
}

fn screen_str(screen: Screen) -> &'static str {
    match screen {
        Screen::Items => "items",
        Screen::Equipment => "equipment",
        Screen::Students => "students",
        Screen::Shops => "shops",
    }
}

/// Formats the currently recognized `Screen` and reading rate into a JSON object.
pub fn screen_json(status: &Status, screen: Option<Screen>) -> Value {
    match status {
        Status::Reading { list, fps, dropped } => json!({
            "kind": screen_str(*list),
            "fps": fps,
            "dropped": dropped,
        }),
        _ => json!({
            "kind": screen.map(screen_str),
            "fps": Value::Null,
            "dropped": Value::Null,
        }),
    }
}

/// Formats `Place` into a structured JSON object (or `null` when unknown).
pub fn place_json(place: Option<Place>) -> Value {
    match place {
        None => Value::Null,
        Some(Place::Shop(name)) => json!({ "kind": "shop", "name": name }),
        Some(Place::Screen(name)) => json!({ "kind": "screen", "name": name }),
        Some(Place::Schedule(school)) => json!({ "kind": "schedule", "name": school }),
    }
}

fn observation_to_json(
    obs: &LiveObservation,
    frame_available: bool,
    overlay_active: bool,
    aoi_window_available: bool,
) -> Value {
    let (status_str, status_detail) = status_label(&obs.status);
    let frame_age_ms = obs
        .window
        .last_frame_at
        .map(|t| t.elapsed().as_millis() as u64);
    let origin = obs.window.origin.map(|(x, y)| json!({ "x": x, "y": y }));
    let size = obs
        .window
        .size
        .map(|(width, height)| json!({ "width": width, "height": height }));
    json!({
        "app": {
            "name": "bluearchive-aoi",
            "version": crate::app::VERSION,
            "aoi_window_available": aoi_window_available,
        },
        "status": status_str,
        "status_detail": status_detail,
        "paused": obs.paused,
        "game_window": {
            "found": obs.window.found,
            "source": obs.window.source.map(CaptureSource::as_str),
            "origin": origin,
            "size": size,
            "in_front": obs.window.in_front,
            "backend": obs.window.backend.map(CaptureBackend::as_str),
            "frame_available": frame_available,
            "last_frame_epoch_ms": obs.window.last_frame_epoch_ms,
            "frame_age_ms": frame_age_ms,
            "frame_count": obs.window.frame_count,
            "changed_frame_count": obs.window.changed_frame_count,
        },
        "screen": screen_json(&obs.status, obs.screen),
        "place": place_json(obs.place),
        "overlay": {
            "active": overlay_active,
        },
        "counts": {
            "items": obs.counts.items,
            "equipment": obs.counts.equipment,
            "shops": obs.counts.shops,
            "students": obs.counts.students,
            "credits": obs.counts.credits,
        },
        "diagnostics": {
            "last_read_kind": obs.diagnostics.last_read_kind,
            "last_list_cells": obs.diagnostics.last_list_cells,
            "last_list_identified": obs.diagnostics.last_list_identified,
            "last_list_counted": obs.diagnostics.last_list_counted,
            "last_student_id": obs.diagnostics.last_student_id,
            "last_shop_name": obs.diagnostics.last_shop_name,
            "last_shop_offers": obs.diagnostics.last_shop_offers,
            "capture_error": obs.diagnostics.capture_error,
        },
    })
}

#[cfg(windows)]
mod platform_window {
    use std::ptr::null_mut;

    use image::RgbImage;
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, RGBQUAD,
            ReleaseDC, SelectObject,
        },
        Storage::Xps::PrintWindow,
        System::Threading::GetCurrentProcessId,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
                IsIconic, IsWindow, IsWindowVisible, PW_RENDERFULLCONTENT, WS_EX_TOOLWINDOW,
                WS_EX_TRANSPARENT,
            },
        },
    };

    use super::WindowCaptureError;

    struct DpiGuard(DPI_AWARENESS_CONTEXT);

    impl DpiGuard {
        fn enter() -> Self {
            // SAFETY: restores the thread's previous DPI awareness context on drop.
            let prev =
                unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            Self(prev)
        }
    }

    impl Drop for DpiGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `SetThreadDpiAwarenessContext`.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }

    struct ScreenDc(HDC);

    impl Drop for ScreenDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `GetDC(null_mut())`.
                unsafe { ReleaseDC(null_mut(), self.0) };
            }
        }
    }

    struct MemDc(HDC);

    impl Drop for MemDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `CreateCompatibleDC`.
                unsafe { DeleteDC(self.0) };
            }
        }
    }

    struct SelectedDib {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
    }

    impl Drop for SelectedDib {
        fn drop(&mut self) {
            // SAFETY: restores the original object before deleting the DIBSection.
            unsafe {
                if !self.previous.is_null() {
                    SelectObject(self.dc, self.previous);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
            }
        }
    }

    struct SearchCtx {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn enum_own_window(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: `lparam` points to `SearchCtx` on the caller's stack for the duration of
        // `EnumWindows`.
        let ctx = unsafe { &mut *(lparam as *mut SearchCtx) };
        let mut pid = 0u32;
        // SAFETY: querying window metadata on an enumerated HWND.
        unsafe {
            GetWindowThreadProcessId(hwnd, &raw mut pid);
            if pid != ctx.pid || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT)) != 0 {
                return 1;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &raw mut rect) == 0
                || rect.right <= rect.left
                || rect.bottom <= rect.top
            {
                return 1;
            }
        }
        ctx.found = hwnd;
        0
    }

    fn resolve_hwnd(recorded: Option<isize>) -> Option<HWND> {
        if let Some(raw) = recorded
            && raw != 0
        {
            let hwnd = raw as HWND;
            // SAFETY: `IsWindow` validates an arbitrary window handle safely.
            if unsafe { IsWindow(hwnd) } != 0 {
                return Some(hwnd);
            }
        }
        // SAFETY: enumerates top-level windows to locate this process's visible main window.
        let pid = unsafe { GetCurrentProcessId() };
        let mut ctx = SearchCtx {
            pid,
            found: null_mut(),
        };
        // SAFETY: `ctx` outlives `EnumWindows` and `enum_own_window` writes only into `ctx`.
        unsafe {
            EnumWindows(Some(enum_own_window), (&raw mut ctx) as LPARAM);
        }
        (!ctx.found.is_null()).then_some(ctx.found)
    }

    pub fn is_window_available(recorded: Option<isize>) -> bool {
        let Some(hwnd) = resolve_hwnd(recorded) else {
            return false;
        };
        // SAFETY: `hwnd` passed `IsWindow` above.
        unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 }
    }

    fn window_dimensions(hwnd: HWND) -> Result<(u32, u32), WindowCaptureError> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `rect` is a valid out-pointer and `hwnd` is a valid window handle.
        if unsafe { GetWindowRect(hwnd, &raw mut rect) } == 0 {
            return Err(WindowCaptureError::Failed(
                "Aoi ウィンドウの矩形を取得できませんでした".to_owned(),
            ));
        }
        let Ok(width) = u32::try_from(rect.right - rect.left) else {
            return Err(WindowCaptureError::Unavailable(
                "Aoi ウィンドウの幅が 0 以下です".to_owned(),
            ));
        };
        let Ok(height) = u32::try_from(rect.bottom - rect.top) else {
            return Err(WindowCaptureError::Unavailable(
                "Aoi ウィンドウの高さが 0 以下です".to_owned(),
            ));
        };
        if width == 0 || height == 0 {
            return Err(WindowCaptureError::Unavailable(
                "Aoi ウィンドウのサイズが 0 です".to_owned(),
            ));
        }
        Ok((width, height))
    }

    fn create_dib(screen: HDC, width: u32, height: u32) -> Option<(HBITMAP, *mut u8)> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        // SAFETY: `bmi` and `bits` are valid for the duration of `CreateDIBSection`.
        let bitmap = unsafe {
            CreateDIBSection(
                screen,
                &raw const bmi,
                DIB_RGB_COLORS,
                &raw mut bits,
                null_mut(),
                0,
            )
        };
        if bitmap.is_null() || bits.is_null() {
            return None;
        }
        Some((bitmap, bits.cast::<u8>()))
    }

    pub fn capture_window(recorded: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
        let Some(hwnd) = resolve_hwnd(recorded) else {
            return Err(WindowCaptureError::Unavailable(
                "Aoi のウィンドウは開いていません".to_owned(),
            ));
        };
        // SAFETY: `hwnd` was validated by `IsWindow`.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                return Err(WindowCaptureError::Unavailable(
                    "Aoi のウィンドウは非表示です".to_owned(),
                ));
            }
            if IsIconic(hwnd) != 0 {
                return Err(WindowCaptureError::Unavailable(
                    "Aoi のウィンドウは最小化されています".to_owned(),
                ));
            }
        }

        let _dpi = DpiGuard::enter();
        let (width, height) = window_dimensions(hwnd)?;

        // SAFETY: GDI resources are owned by RAII drop guards (`ScreenDc`, `MemDc`, `SelectedDib`).
        let screen = ScreenDc(unsafe { GetDC(null_mut()) });
        if screen.0.is_null() {
            return Err(WindowCaptureError::Failed(
                "画面 DC の取得に失敗しました".to_owned(),
            ));
        }
        // SAFETY: `screen.0` is a valid screen DC.
        let mem = MemDc(unsafe { CreateCompatibleDC(screen.0) });
        if mem.0.is_null() {
            return Err(WindowCaptureError::Failed(
                "メモリ DC の作成に失敗しました".to_owned(),
            ));
        }
        let Some((bitmap, bits)) = create_dib(screen.0, width, height) else {
            return Err(WindowCaptureError::Failed(
                "DIBSection の作成に失敗しました".to_owned(),
            ));
        };
        // SAFETY: `bitmap` is a valid DIBSection selected into `mem.0` and restored on drop.
        let previous = unsafe { SelectObject(mem.0, bitmap) };
        let _selected = SelectedDib {
            dc: mem.0,
            bitmap,
            previous,
        };

        let pixel_count = (width as usize) * (height as usize);
        let byte_len = pixel_count * 4;
        // SAFETY: `CreateDIBSection` allocated `width * height * 4` bytes at `bits`.
        let raw_bgra = unsafe { std::slice::from_raw_parts_mut(bits, byte_len) };
        raw_bgra.fill(0);

        // SAFETY: `PrintWindow` draws `hwnd` into `mem.0` (which holds the `width x height` DIB).
        let printed = unsafe {
            PrintWindow(hwnd, mem.0, PW_RENDERFULLCONTENT) != 0 || PrintWindow(hwnd, mem.0, 0) != 0
        };
        if !printed {
            return Err(WindowCaptureError::Failed(
                "PrintWindow による Aoi ウィンドウ撮影に失敗しました".to_owned(),
            ));
        }

        let mut rgb = Vec::with_capacity(pixel_count * 3);
        for bgra in raw_bgra.as_chunks::<4>().0 {
            rgb.push(bgra[2]);
            rgb.push(bgra[1]);
            rgb.push(bgra[0]);
        }
        RgbImage::from_raw(width, height, rgb)
            .ok_or_else(|| WindowCaptureError::Failed("画像バッファサイズが不整合です".to_owned()))
    }
}

#[cfg(not(windows))]
mod platform_window {
    use image::RgbImage;

    use super::WindowCaptureError;

    pub fn is_window_available(_recorded: Option<isize>) -> bool {
        false
    }

    pub fn capture_window(_recorded: Option<isize>) -> Result<RgbImage, WindowCaptureError> {
        Err(WindowCaptureError::Unsupported(
            "Aoi ウィンドウの撮影は Windows のみ対応しています".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Instant};

    use image::{Rgb, RgbImage};
    use serde_json::json;

    use super::{
        CaptureBackend, CaptureSource, DataCounts, FrameMeta, ImageOutputFormat, LiveObservation,
        LiveState, OverlayComposition, OverlayCompositor, RecognitionDiagnostics, ScreenshotTarget,
        WindowRect, base64_encode, encode_image, save_temp_screenshot,
    };
    use crate::watch::{Place, Screen, Status};

    struct TestOverlay;

    impl OverlayCompositor for TestOverlay {
        fn is_active(&self) -> bool {
            true
        }

        fn composite(&self, base: &RgbImage, _obs: &LiveObservation) -> OverlayComposition {
            let mut img = base.clone();
            if img.width() > 0 && img.height() > 0 {
                img.put_pixel(0, 0, Rgb([250, 10, 20]));
            }
            OverlayComposition {
                image: img,
                overlay_active: true,
                overlay_meta: Some(json!({ "mark_count": 1 })),
            }
        }
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "", "empty input encodes empty");
        assert_eq!(base64_encode(b"f"), "Zg==", "1-byte vector");
        assert_eq!(base64_encode(b"fo"), "Zm8=", "2-byte vector");
        assert_eq!(base64_encode(b"foo"), "Zm9v", "3-byte vector");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==", "4-byte vector");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=", "5-byte vector");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy", "6-byte vector");
        assert_eq!(
            base64_encode(&[0x00, 0xff, 0x80, 0x7f]),
            "AP+Afw==",
            "binary bytes vector"
        );
    }

    #[test]
    fn encode_image_supports_png_jpeg_and_aspect_preserving_resize() {
        let img = RgbImage::from_fn(400, 200, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });

        let png = encode_image(img.clone(), ImageOutputFormat::Png, None).expect("png encodes");
        assert_eq!((png.width, png.height), (400, 200), "png keeps size");
        assert_eq!(
            (png.original_width, png.original_height),
            (400, 200),
            "png keeps original size"
        );
        assert!(
            png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "png signature present"
        );

        let jpeg =
            encode_image(img, ImageOutputFormat::Jpeg, Some(200)).expect("resized jpeg encodes");
        assert_eq!(
            (jpeg.width, jpeg.height),
            (200, 100),
            "jpeg resizes preserving aspect ratio"
        );
        assert_eq!(
            (jpeg.original_width, jpeg.original_height),
            (400, 200),
            "jpeg reports original size"
        );
        assert!(
            jpeg.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "jpeg SOI signature present"
        );
    }

    #[test]
    fn save_temp_screenshot_writes_safe_unique_file_under_target_dir() {
        let dir =
            std::env::temp_dir().join(format!("bluearchive-aoi-live-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = save_temp_screenshot(&dir, ScreenshotTarget::Game, ImageOutputFormat::Png, b"abc")
            .expect("first temp file writes");
        let p2 = save_temp_screenshot(
            &dir,
            ScreenshotTarget::Overlay,
            ImageOutputFormat::Jpeg,
            b"def",
        )
        .expect("second temp file writes");
        assert_eq!(p1.parent(), Some(dir.as_path()), "p1 stays under dir");
        assert_eq!(p2.parent(), Some(dir.as_path()), "p2 stays under dir");
        assert_ne!(p1, p2, "generated filenames are unique");
        assert_eq!(
            std::fs::read(&p1).expect("read p1"),
            b"abc",
            "p1 content matches"
        );
        assert_eq!(
            std::fs::read(&p2).expect("read p2"),
            b"def",
            "p2 content matches"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_state_tracks_window_rect_sources_diagnostics_and_overlay_hook() {
        let state = LiveState::new();
        assert!(!state.has_game_frame(), "no frame initially");
        assert!(state.window_rect().is_none(), "no window rect initially");
        assert!(!state.overlay_active(), "overlay inactive by default");

        let base = RgbImage::from_pixel(160, 90, Rgb([10, 20, 30]));
        let plain = state.composite_overlay(base.clone(), &state.snapshot());
        assert!(!plain.overlay_active, "default compositor reports inactive");
        assert_eq!(
            plain.image.as_raw(),
            base.as_raw(),
            "default compositor preserves raw frame"
        );

        state.set_overlay_compositor(Some(Arc::new(TestOverlay)));
        assert!(state.overlay_active(), "custom compositor reports active");
        let composed = state.composite_overlay(base, &state.snapshot());
        assert!(composed.overlay_active, "custom compositor marks active");
        assert_eq!(
            *composed.image.get_pixel(0, 0),
            Rgb([250, 10, 20]),
            "custom compositor modifies output pixels"
        );

        state.set_counts(DataCounts {
            items: 120,
            equipment: 45,
            shops: 6,
            students: 88,
            credits: Some(9_876_543),
        });
        state.record_frame(FrameMeta {
            source: CaptureSource::Window,
            origin: Some((50, 80)),
            size: (1920, 1080),
            in_front: true,
            backend: CaptureBackend::Gpu,
            frame_changed: true,
            now: Instant::now(),
        });
        state.set_status(Status::Reading {
            list: Screen::Items,
            fps: 59.5,
            dropped: 1,
        });
        state.record_reading(
            Some(Screen::Items),
            Some(Place::Shop("総力戦")),
            RecognitionDiagnostics {
                last_read_kind: "items",
                last_list_cells: Some(24),
                last_list_identified: Some(24),
                last_list_counted: Some(23),
                ..Default::default()
            },
        );
        assert_eq!(
            state.window_rect(),
            Some(WindowRect {
                origin: (50, 80),
                size: (1920, 1080),
                in_front: true,
            }),
            "window_rect returns PC client area for overlay consumers"
        );

        let json = state.state_json();
        assert_eq!(json["status"], "reading", "status label matches");
        assert_eq!(
            json["game_window"]["source"], "window",
            "source label matches"
        );
        assert_eq!(json["game_window"]["backend"], "gpu", "backend matches");
        assert_eq!(json["game_window"]["origin"]["x"], 50, "origin x matches");
        assert_eq!(json["game_window"]["size"]["width"], 1920, "width matches");
        assert_eq!(json["game_window"]["in_front"], true, "in_front matches");
        assert_eq!(json["screen"]["kind"], "items", "screen kind matches");
        assert_eq!(json["place"]["kind"], "shop", "place kind matches");
        assert_eq!(json["overlay"]["active"], true, "overlay active matches");
        assert_eq!(json["counts"]["items"], 120, "items count matches");
        assert_eq!(
            json["diagnostics"]["last_list_cells"], 24,
            "diagnostics cells match"
        );

        // Disconnecting an unrelated source does not wipe active window state.
        state.note_source_gone(CaptureSource::Phone);
        assert_eq!(
            state.state_json()["game_window"]["found"],
            true,
            "unrelated source disconnect preserves window state"
        );

        state.note_source_gone(CaptureSource::Window);
        assert_eq!(
            state.state_json()["status"],
            "no_game",
            "window disconnect returns to no_game"
        );
        assert!(
            state.window_rect().is_none(),
            "window_rect clears when window closes"
        );
    }
}
