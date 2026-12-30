//! Watches Blue Archive: captures its window while it runs and reads the item
//! list from the newest frame, dropping frames the reader could not keep up with.
//! The game runs on Windows only; elsewhere there is nothing to capture yet,
//! and what carries the frames lies unused.
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub(crate) mod window;

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use image::RgbImage;
use serde::Serialize;

use crate::{
    Frame as Shown, List, Recognizer, Row,
    android::{Link, Phone},
    bounty::{self, BountySeen},
    broadcast::{Cast, Receiver},
    commission::{self, CommissionSeen},
    guide::ShopView,
    keep::{Kept, now},
    ledger::{self, Ledger},
    live::{
        CaptureBackend, CaptureSource, FrameMeta, FrameSource, LiveState, RecognitionDiagnostics,
    },
    mission::{self, MissionSeen},
    quantity::Count,
    schedule::{self, ScheduleChosenSeen, ScheduleRoomsSeen, ScheduleSeen},
    screen,
    scrimmage::{self, ScrimmageSeen},
    shop::{Seen as ShopSeen, Shelves, ShopRow},
    student::{Training, roster::Roster},
    tally::{CONFIRM, Tally},
};

/// What the watcher is doing, for the window.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    /// Blue Archive is not running (or shows no window).
    NoGame,
    /// Nothing can be captured where the app runs: the game is Windows'.
    NoSource,
    /// The game shows something other than a list in its default order.
    OtherScreen,
    /// `list` is being read, `fps` frames a second; `dropped` frames arrived
    /// while the reader was busy and were replaced by newer ones.
    Reading {
        list: Screen,
        fps: f32,
        dropped: u32,
    },
    /// The window cannot be captured.
    Failed { message: String },
    /// The user paused the reading.
    Paused,
    /// The game is drawn too small to read (see `screen::too_small`).
    TooSmall,
}

/// What can be read: a list, the student screen or the shop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    Items,
    Equipment,
    Students,
    Shops,
}

/// Where the game is, for the window to follow (its work tab opens what the
/// game shows): a shop by its name, a screen by its title (see `title`), or
/// the schedule with a location chosen, by the school whose goods the location
/// gives (see `schedule`; none at a location that gives no one school's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Place {
    Shop(&'static str),
    Screen(&'static str),
    Schedule(Option<&'static str>),
}

/// Where the game is on a screen nothing is counted from: the screen its title
/// tells; with the schedule's location chosen, the school the location's name
/// tells; and under that screen's dialog, which dims the title, the school
/// the first room's name tells (the user's 2026-11-23 「更に中の画面へ画面遷移
/// すると…対象外の画面になってしまう」「左上の「ゲヘナ第一校舎」を認識する」).
pub fn place_of(recognizer: &Recognizer, shot: &RgbImage) -> Option<Place> {
    match recognizer.read_title(shot) {
        Some(schedule::CHOSEN) => {
            let school = recognizer.read_location(shot).and_then(|l| l.school);
            Some(Place::Schedule(school))
        }
        Some(name) => Some(Place::Screen(name)),
        None => recognizer
            .read_first_room(shot)
            .map(|location| Place::Schedule(location.school)),
    }
}

/// A student seen, for the window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StudentRow {
    pub id: i64,
    pub name: String,
    pub training: Training,
}

/// Cumulative confirmed-read and updated entry counts during the current visit to an item or
/// equipment list screen, reset upon leaving the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ListProgress {
    pub list: List,
    pub read: u32,
    pub updated: u32,
}

/// What changed in a tally, in the link to a phone, or in waiting for a
/// streaming app.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    List(List, Vec<Row>),
    /// Live confirmed-read and updated entry counts during the current list screen visit for the
    /// Windows game overlay, or `None` once the game leaves the list screen.
    ListProgress(Option<ListProgress>),
    Students(Vec<StudentRow>),
    Credits(u64),
    Shops(Vec<ShopRow>),
    /// Where the game is now, or nowhere the window follows.
    Place(Option<Place>),
    /// Live visible shop card rectangles (1920x1080 logical coordinates) updated at up to 30 fps
    /// while scrolling so the Windows game overlay tracks purchase buttons cleanly.
    ShopView(ShopView),
    /// Observed 学園交流会 (Scrimmage) screen and ticket counter for the Windows overlay.
    Scrimmage(Option<ScrimmageSeen>),
    /// Observed 特別依頼 (Special Commission) screen for the Windows overlay.
    Commission(Option<CommissionSeen>),
    /// Observed 任務 (Mission) screen state (Area, Normal/Hard tab, visible stage rows) for
    /// the Windows overlay.
    Mission(Option<MissionSeen>),
    /// Observed 指名手配 (Bounty) Location Select cards for the Windows overlay.
    Bounty(Option<BountySeen>),
    /// Observed スケジュール (Schedule) Location Select cards for the Windows overlay.
    Schedule(Option<ScheduleSeen>),
    /// Observed スケジュールを選択 (chosen schedule location) map screen for the Windows overlay.
    ScheduleChosen(Option<ScheduleChosenSeen>),
    /// Observed 「すべてのスケジュール」 (All Schedules) room dialog for the Windows overlay.
    ScheduleRooms(Option<ScheduleRoomsSeen>),
    Phone(Link),
    Cast(Cast),
}

#[derive(Debug, Clone, PartialEq, Default)]
enum Game {
    #[default]
    Absent,
    /// Where the game cannot run (see `start`).
    #[cfg_attr(windows, allow(dead_code))]
    NoSource,
    Failed(String),
    Captured,
}

/// What the last frame read showed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Sight {
    #[default]
    Other,
    /// The game drawn too small to read (see `screen::too_small`).
    TooSmall,
    Screen(Screen),
}

/// What the two threads know, from which the status follows.
#[derive(Debug, Clone, PartialEq, Default)]
struct Seen {
    game: Game,
    sight: Sight,
    fps: f32,
    dropped: u32,
    /// Whether the user paused the reading.
    paused: bool,
    /// Whether a phone's screen comes in (see `android`), read as the game's
    /// window is.
    phone: bool,
    /// Whether a streaming app's stream comes in (see `broadcast`), read so too.
    cast: bool,
}

fn status(seen: &Seen) -> Status {
    if seen.paused {
        return Status::Paused;
    }
    let game = if seen.phone || seen.cast {
        &Game::Captured
    } else {
        &seen.game
    };
    match game {
        Game::Absent => Status::NoGame,
        Game::NoSource => Status::NoSource,
        Game::Failed(message) => Status::Failed {
            message: message.clone(),
        },
        Game::Captured => match seen.sight {
            Sight::Screen(list) => Status::Reading {
                list,
                fps: seen.fps,
                dropped: seen.dropped,
            },
            Sight::TooSmall => Status::TooSmall,
            Sight::Other => Status::OtherScreen,
        },
    }
}

type Report = dyn Fn(&Status, Option<Update>) + Send + Sync;

/// Keeps what is seen and reports the status whenever it changes.
struct Board {
    seen: Mutex<(Seen, Option<Status>)>,
    live: LiveState,
    report: Box<Report>,
}

impl Board {
    fn update(&self, change: impl FnOnce(&mut Seen)) {
        let mut guard = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        change(&mut guard.0);
        let now = status(&guard.0);
        if guard.1.as_ref() != Some(&now) {
            self.live.set_status(now.clone());
            (self.report)(&now, None);
            guard.1 = Some(now);
        }
    }

    fn changed(&self, update: Update) {
        if let Update::Place(place) = &update {
            self.live.set_place(*place);
        }
        let guard = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        (self.report)(&status(&guard.0), Some(update));
    }
}

/// Active capture cadence cap while on target/overlay screens with motion: 33.35 ms
/// (~29.985 fps, strictly < 30 fps long-run throughput while holding ~29-30 fps on jittery
/// 60 Hz `VSync` streams).
pub(crate) const READING: Duration = Duration::from_micros(33_350);
/// Throttled capture cadence while a target/overlay screen stays pixel-identical (~5.5 fps).
pub(crate) const STATIC_TARGET: Duration = Duration::from_millis(180);
/// Resting capture cadence on non-target screens (`OtherScreen`) or background window (~3.3 fps).
pub(crate) const RESTING: Duration = Duration::from_millis(300);
/// Consecutive unchanged target frames before dropping from `READING` to `STATIC_TARGET`
/// (~0.5 s at 30 fps, well after `CONFIRM` settles).
const STATIC_AFTER_FRAMES: u32 = 15;
/// Consecutive non-active frames required before throttling from `READING` to `RESTING`
/// (~0.5 s at 30 fps).
const REST_AFTER_FRAMES: u32 = 15;

/// Whether `place` is a screen Aoi follows (work tab / Windows overlay), which stays at
/// active cadence instead of throttling to `RESTING`.
fn is_active_place(place: Option<Place>) -> bool {
    match place {
        Some(Place::Shop(_) | Place::Screen(_) | Place::Schedule(_)) => true,
        None => false,
    }
}

/// Adaptive capture cadence tier chosen by `AdaptivePace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaceMode {
    /// Active target or overlay screen with recent motion (<= 30 fps).
    Active,
    /// Target or overlay screen that has remained pixel-identical beyond hysteresis.
    StaticTarget,
    /// Non-target screen (`OtherScreen`) or background game window (`!in_front`).
    Resting,
}

impl PaceMode {
    /// Target interval between accepted capture frames for this mode.
    pub(crate) const fn interval(self) -> Duration {
        match self {
            Self::Active => READING,
            Self::StaticTarget => STATIC_TARGET,
            Self::Resting => RESTING,
        }
    }

    /// Target interval in microseconds for lock-free sharing with WGC callbacks.
    pub(crate) const fn interval_us(self) -> u32 {
        self.interval().as_micros() as u32
    }
}

/// Pure hysteresis state machine selecting capture cadence across active motion (<= 30 fps),
/// sustained static target screens (~5.5 fps), non-target `OtherScreen` (~3.3 fps), and
/// background game windows (`!in_front`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdaptivePace {
    mode: PaceMode,
    inactive_streak: u32,
    static_streak: u32,
    in_front: bool,
}

impl Default for AdaptivePace {
    fn default() -> Self {
        Self {
            mode: PaceMode::Active,
            inactive_streak: 0,
            static_streak: 0,
            in_front: true,
        }
    }
}

impl AdaptivePace {
    /// Current cadence tier.
    pub(crate) const fn mode(&self) -> PaceMode {
        self.mode
    }

    /// Current target interval between accepted capture frames.
    pub(crate) const fn interval(&self) -> Duration {
        self.mode.interval()
    }

    /// Updates hysteresis with whether the processed frame was on a target/overlay screen
    /// (`active`) and whether pixels changed (`frame_changed`), returning the resulting mode.
    pub(crate) fn observe(&mut self, active: bool, frame_changed: bool) -> PaceMode {
        if !self.in_front {
            if active {
                self.inactive_streak = 0;
            } else {
                self.static_streak = 0;
                self.inactive_streak = self.inactive_streak.saturating_add(1);
            }
            self.mode = PaceMode::Resting;
            return self.mode;
        }
        if active {
            self.inactive_streak = 0;
            if frame_changed {
                self.static_streak = 0;
                self.mode = PaceMode::Active;
            } else {
                self.static_streak = self.static_streak.saturating_add(1);
                self.mode = if self.static_streak >= STATIC_AFTER_FRAMES {
                    PaceMode::StaticTarget
                } else {
                    PaceMode::Active
                };
            }
        } else {
            self.static_streak = 0;
            self.inactive_streak = self.inactive_streak.saturating_add(1);
            if self.inactive_streak >= REST_AFTER_FRAMES {
                self.mode = PaceMode::Resting;
            } else if self.mode == PaceMode::StaticTarget {
                // Leaving a static target screen wakes to active cadence while transition settles.
                self.mode = PaceMode::Active;
            }
        }
        self.mode
    }

    /// Updates whether the PC game window is in the foreground. Dropping to background enters
    /// `Resting` immediately; returning to foreground wakes to `Active` immediately (`woke = true`).
    pub(crate) fn set_in_front(&mut self, in_front: bool) -> (PaceMode, bool) {
        if self.in_front == in_front {
            return (self.mode, false);
        }
        self.in_front = in_front;
        if in_front {
            self.inactive_streak = 0;
            self.static_streak = 0;
            self.mode = PaceMode::Active;
            (self.mode, true)
        } else {
            self.mode = PaceMode::Resting;
            (self.mode, false)
        }
    }

    /// Forces resting immediately (for example, while paused).
    pub(crate) fn force_rest(&mut self) -> PaceMode {
        self.inactive_streak = REST_AFTER_FRAMES;
        self.static_streak = 0;
        self.mode = PaceMode::Resting;
        self.mode
    }

    /// Wakes immediately back to active <= 30 fps cadence (for example, on resume).
    pub(crate) fn wake(&mut self) -> PaceMode {
        self.inactive_streak = 0;
        self.static_streak = 0;
        self.in_front = true;
        self.mode = PaceMode::Active;
        self.mode
    }
}

/// When the next frame is due: separates non-destructive readiness checks from committing
/// `last` so a skipped or contended capture never burns a pace window.
#[derive(Debug, Default)]
struct Pace {
    /// When the last accepted frame was taken.
    last: Option<Instant>,
    /// Adaptive hysteresis controlling active (<= 30 fps), static target, and resting cadence.
    adaptive: AdaptivePace,
}

impl Pace {
    /// Whether a frame arriving at `now` is due without mutating `last`.
    fn is_due(&self, now: Instant) -> bool {
        let apart = self.adaptive.interval();
        self.last
            .is_none_or(|last| now.duration_since(last) >= apart)
    }

    /// Commits `now` as the timestamp of the last accepted frame.
    fn commit(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// Checks whether a frame at `now` is due and commits immediately when accepted.
    fn due(&mut self, now: Instant) -> bool {
        if !self.is_due(now) {
            return false;
        }
        self.commit(now);
        true
    }

    /// Records a processed frame's activity/change state and returns `(mode, woke)` where
    /// `woke` is true whenever pacing stepped back up to `Active`.
    fn note_frame(&mut self, active: bool, frame_changed: bool) -> (PaceMode, bool) {
        let prev = self.adaptive.mode();
        let next = self.adaptive.observe(active, frame_changed);
        let woke = prev != PaceMode::Active && next == PaceMode::Active;
        if woke {
            self.last = None;
        }
        (next, woke)
    }

    fn set_in_front(&mut self, in_front: bool) -> (PaceMode, bool) {
        let (mode, woke) = self.adaptive.set_in_front(in_front);
        if woke {
            self.last = None;
        }
        (mode, woke)
    }

    fn force_rest(&mut self) -> PaceMode {
        self.adaptive.force_rest()
    }

    fn wake(&mut self) -> PaceMode {
        self.last = None;
        self.adaptive.wake()
    }
}

/// Strategy for reading back a changed GPU frame on the reader thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuReadStrategy {
    /// Previous frame was a target screen: skip top-bar/shop pre-probes and read the
    /// normalized full frame directly in a single GPU sync and lock.
    DirectFull,
    /// Previous frame was not a target screen (or after resync): probe the small top-bar
    /// strip and 4-byte shop menu flag before committing to a full-frame readback.
    ProbeTopStrip,
}

/// Tracks whether the reader can take the single-sync consecutive-target fast path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TargetFastPath {
    prev_was_target: bool,
}

impl TargetFastPath {
    fn strategy(self) -> GpuReadStrategy {
        if self.prev_was_target {
            GpuReadStrategy::DirectFull
        } else {
            GpuReadStrategy::ProbeTopStrip
        }
    }

    fn record(&mut self, was_target: bool) {
        self.prev_was_target = was_target;
    }

    fn reset(&mut self) {
        self.prev_was_target = false;
    }
}

/// Work queued for the reader thread.
enum WorkItem {
    /// A CPU-resident frame (Android ADB, RTMP stream, or Windows CPU fallback).
    Cpu(Arc<RgbImage>),
    /// A newly copied Windows GPU incoming texture awaiting reader-side diff and readback.
    #[cfg(windows)]
    GpuIncoming,
}

/// Decision made when submitting an ingested GPU frame to the reader slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuQueueAction {
    /// Do not enqueue anything (slot still occupied, no dimensions, or `CONFIRM` settled).
    Skip,
    /// Queue a changed frame for ROI readback on the reader thread.
    Changed { width: u32, height: u32 },
    /// Queue a zero-readback repeat so `CONFIRM` settles.
    StillRepeat,
}

/// Pure state machine tracking `CONFIRM` repeat convergence and pause/source resync
/// for GPU-resident frames.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct GpuSync {
    /// Consecutive unchanged frames actually accepted into the reader slot since the last
    /// `Changed` frame.
    still_streak: u8,
    /// Whether the next valid frame must force a fresh GPU readback even if unchanged.
    need_resync: bool,
}

impl GpuSync {
    /// Marks that the next valid GPU frame must force a fresh readback and resets `still_streak`.
    fn mark_resync(&mut self) {
        self.need_resync = true;
        self.still_streak = 0;
    }

    /// Decides what to enqueue for an ingested GPU frame given whether the frame changed,
    /// its current resident dimensions `(width, height)`, and whether the reader slot is empty.
    fn next_action(
        &mut self,
        changed: bool,
        dims: Option<(u32, u32)>,
        slot_empty: bool,
    ) -> GpuQueueAction {
        if changed || self.need_resync {
            if let Some((width, height)) = dims {
                self.need_resync = false;
                self.still_streak = 0;
                return GpuQueueAction::Changed { width, height };
            }
            return GpuQueueAction::Skip;
        }
        if self.still_streak < CONFIRM && slot_empty {
            self.still_streak += 1;
            GpuQueueAction::StillRepeat
        } else {
            GpuQueueAction::Skip
        }
    }
}

/// Reader queue slot paired with resync flags under one mutex so capture, pause, source
/// switches, and reader wakeups cannot race on resync handoff.
#[derive(Default)]
struct Slot {
    item: Option<WorkItem>,
    resync: bool,
    /// Set on pause/resume, GPU loss, or source disconnect so the reader drops cached overlay
    /// deduplication state and re-emits active overlays once `Core` cleared its live marks.
    overlay_resync: bool,
}

/// The newest frame, replaced by every new one until the reader takes it.
struct Latest {
    frame: Mutex<Slot>,
    ready: Condvar,
    /// Most recent CPU-delivered frame (Android / RTMP / fallback) for on-demand readback.
    last_cpu: Mutex<Option<Arc<RgbImage>>>,
    /// GPU-resident D3D11 capture pipeline shared with the reader and on-demand MCP readback.
    #[cfg(windows)]
    gpu: Arc<Mutex<Option<gpu::CapturePipeline>>>,
    /// Frames replaced before the reader took them.
    dropped: AtomicU32,
    /// Whether reading is paused by the user (shared with `Phone`).
    paused: Arc<AtomicBool>,
    /// Whether a phone's screen comes in, by ADB or from a streaming app:
    /// then the game's window is left out, one game read at a time.
    phone: AtomicBool,
    cast: AtomicBool,
    /// Dynamic target interval in microseconds shared lock-free with the WGC callback.
    target_interval_us: AtomicU32,
    /// Monotonic counter bumped whenever pacing wakes back up to `Active`, so the WGC
    /// callback resets its local throttle timer immediately.
    pace_wake_gen: AtomicU64,
    pace: Mutex<Pace>,
}

impl Default for Latest {
    fn default() -> Self {
        Self {
            frame: Mutex::default(),
            ready: Condvar::new(),
            last_cpu: Mutex::default(),
            #[cfg(windows)]
            gpu: Arc::default(),
            dropped: AtomicU32::new(0),
            paused: Arc::new(AtomicBool::new(false)),
            phone: AtomicBool::new(false),
            cast: AtomicBool::new(false),
            target_interval_us: AtomicU32::new(PaceMode::Active.interval_us()),
            pace_wake_gen: AtomicU64::new(0),
            pace: Mutex::default(),
        }
    }
}

impl Latest {
    /// Whether reading is currently paused.
    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Lock-free fast check for whether WGC callbacks must skip `client_area` and GPU copies
    /// (paused or superseded by an active phone/cast stream).
    #[cfg(windows)]
    pub(crate) fn window_intake_blocked(&self) -> bool {
        self.is_paused() || self.phone.load(Ordering::Relaxed) || self.cast.load(Ordering::Relaxed)
    }

    /// Current dynamic capture interval in microseconds for lock-free WGC callback pacing.
    #[cfg(windows)]
    pub(crate) fn target_interval_us(&self) -> u32 {
        self.target_interval_us.load(Ordering::Acquire)
    }

    /// Monotonic wake generation bumped on resume, foreground recovery, or target-screen wake.
    #[cfg(windows)]
    pub(crate) fn pace_wake_gen(&self) -> u64 {
        self.pace_wake_gen.load(Ordering::Acquire)
    }

    fn sync_pace_atomics(&self, mode: PaceMode, woke: bool) {
        self.target_interval_us
            .store(mode.interval_us(), Ordering::Release);
        if woke {
            self.pace_wake_gen.fetch_add(1, Ordering::Release);
        }
    }

    /// Pauses or resumes reading, ensuring resume forces a fresh GPU readback even on a
    /// static screen.
    fn set_paused(&self, paused: bool) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if paused {
            self.paused.store(true, Ordering::Release);
            slot.item = None;
            slot.resync = true;
            slot.overlay_resync = true;
            *self.last_cpu.lock().unwrap_or_else(PoisonError::into_inner) = None;
        } else {
            if self.paused.load(Ordering::Acquire) {
                slot.resync = true;
                slot.overlay_resync = true;
            }
            self.paused.store(false, Ordering::Release);
        }
        drop(slot);
        let mut pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
        if paused {
            let mode = pace.force_rest();
            self.sync_pace_atomics(mode, false);
        } else {
            let mode = pace.wake();
            self.sync_pace_atomics(mode, true);
        }
    }

    /// Forces the next valid GPU frame to reload from GPU even if unchanged and re-emit overlays.
    fn mark_resync(&self) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        slot.resync = true;
        slot.overlay_resync = true;
    }

    /// Whether a frame come now is taken (see `Pace`): asked before the work of making it.
    fn due(&self) -> bool {
        self.pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(Instant::now())
    }

    /// Updates pacing with whether the PC game window is currently in the foreground.
    #[cfg(windows)]
    pub(crate) fn note_window_front(&self, in_front: bool) {
        let (mode, woke) = self
            .pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_in_front(in_front);
        self.sync_pace_atomics(mode, woke);
    }

    /// Updates adaptive pacing with whether the frame just processed was active and changed.
    fn note_frame(&self, active: bool, frame_changed: bool) {
        let (mode, woke) = self
            .pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note_frame(active, frame_changed);
        self.sync_pace_atomics(mode, woke);
    }

    /// Forces `RESTING` cadence immediately (used while paused).
    fn force_rest(&self) {
        let mode = self
            .pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .force_rest();
        self.sync_pace_atomics(mode, false);
    }

    /// Puts a CPU frame of the game's window, unless paused or a phone's screen comes in.
    fn put_window(&self, frame: RgbImage) {
        if !self.is_paused()
            && !self.phone.load(Ordering::Relaxed)
            && !self.cast.load(Ordering::Relaxed)
        {
            self.put(frame);
        }
    }

    /// Notifies the reader thread that a new GPU incoming texture has been copied.
    #[cfg(windows)]
    fn notify_gpu_incoming(&self) -> bool {
        if self.is_paused()
            || self.phone.load(Ordering::Relaxed)
            || self.cast.load(Ordering::Relaxed)
        {
            return false;
        }
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_paused()
            || self.phone.load(Ordering::Relaxed)
            || self.cast.load(Ordering::Relaxed)
        {
            return false;
        }
        if slot.item.replace(WorkItem::GpuIncoming).is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.ready.notify_one();
        true
    }

    /// Releases the GPU-resident capture pipeline when the game window closes.
    #[cfg(windows)]
    fn clear_gpu(&self) {
        *self.gpu.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.mark_resync();
    }

    fn put(&self, frame: RgbImage) {
        let shared = Arc::new(frame);
        *self.last_cpu.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&shared));
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        slot.resync = true;
        if slot.item.replace(WorkItem::Cpu(shared)).is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.ready.notify_one();
    }

    fn take(&self) -> (WorkItem, bool, bool) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(frame) = slot.item.take() {
                let resync = std::mem::take(&mut slot.resync);
                let overlay_resync = std::mem::take(&mut slot.overlay_resync);
                return (frame, resync, overlay_resync);
            }
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// On-demand CPU readback of the latest captured frame (native client resolution).
    fn latest_frame(&self) -> Option<RgbImage> {
        self.capture_game().ok().flatten()
    }
}

impl FrameSource for Latest {
    /// Returns whether a captured frame is currently available without triggering GPU readback.
    fn has_frame(&self) -> bool {
        #[cfg(windows)]
        if !self.phone.load(Ordering::Relaxed) && !self.cast.load(Ordering::Relaxed) {
            let guard = self.gpu.lock().unwrap_or_else(PoisonError::into_inner);
            if guard
                .as_ref()
                .is_some_and(|pipe| pipe.dimensions().is_some())
            {
                return true;
            }
        }
        self.last_cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// On-demand CPU readback of the latest captured frame (native client resolution),
    /// propagating GPU readback errors to callers such as MCP tools.
    fn capture_game(&self) -> Result<Option<RgbImage>, String> {
        #[cfg(windows)]
        if !self.phone.load(Ordering::Relaxed) && !self.cast.load(Ordering::Relaxed) {
            let mut guard = self.gpu.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pipe) = guard.as_mut()
                && let Some(image) = pipe.readback_full()?
            {
                return Ok(Some(image));
            }
        }
        Ok(self
            .last_cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            .cloned())
    }
}

/// A coin that is an item takes the count its shop shows, as the frame just taken told it
/// (see `Shelves::held_now`); whether a count of the item list changed.
fn take_coins(recognizer: &Recognizer, shelves: &Shelves, items: &mut Tally) -> bool {
    let mut taken = false;
    for &(shop, coin, count) in shelves.held_now() {
        if let (Some(id), Ok(count)) = (recognizer.coin_item(shop, coin), u32::try_from(count)) {
            taken |= items.take(id, Count::Exact(count));
        }
    }
    taken
}

/// Takes a shop's frame into the item list (see `take_coins`), and reports the item list
/// where that changed it or a purchase seen did (`bought`), and the shops where the item
/// list changed or the frame `changed` a shelf.
fn shop_seen(
    recognizer: &Recognizer,
    shelves: &Shelves,
    items: &mut Tally,
    board: &Board,
    (changed, bought): (bool, bool),
) {
    let taken = take_coins(recognizer, shelves, items) || bought;
    if taken {
        board.changed(Update::List(
            List::Items,
            recognizer.rows(List::Items, items),
        ));
    }
    if taken || changed {
        board.changed(Update::Shops(
            recognizer.shop_rows(shelves.shelves(), items.counts()),
        ));
    }
}

/// The credits change seldom: they are read this far apart.
const CREDITS_APART: Duration = Duration::from_millis(500);

/// Whether the credits are read from a frame come at `now`, `last` the time they were.
fn credits_due(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|last| now.duration_since(last) < CREDITS_APART) {
        return false;
    }
    *last = Some(now);
    true
}

/// What the frames show, taken once `CONFIRM` readings in a row agree: a
/// frame read otherwise now and then changes nothing.
struct Steady<T> {
    known: T,
    streak: Option<(T, u8)>,
}

impl<T: Clone + PartialEq> Steady<T> {
    fn new(known: T) -> Self {
        Self {
            known,
            streak: None,
        }
    }

    /// Take one reading; what is taken when it differs from the known.
    fn observe(&mut self, read: T) -> Option<T> {
        let count = match &mut self.streak {
            Some((value, count)) if *value == read => {
                *count = count.saturating_add(1);
                *count
            }
            _ => {
                self.streak = Some((read.clone(), 1));
                1
            }
        };
        (count == CONFIRM && self.known != read).then(|| {
            self.known = read.clone();
            read
        })
    }
}

/// The credits read, taken as `Steady`; a frame they read nothing from does
/// not part the readings.
struct Credits(Steady<Option<u64>>);

impl Credits {
    /// Take one reading; the credits when they are taken and differ from the
    /// known ones.
    fn observe(&mut self, read: Option<u64>) -> Option<u64> {
        self.0.observe(Some(read?)).flatten()
    }
}

/// The students `known`, in id order, with their names.
pub fn student_rows(recognizer: &Recognizer, known: &BTreeMap<i64, Training>) -> Vec<StudentRow> {
    known
        .iter()
        .map(|(&id, training)| StudentRow {
            id,
            name: recognizer
                .students()
                .iter()
                .find(|(s, _)| *s == id)
                .map_or_default(|(_, name)| name.clone()),
            training: *training,
        })
        .collect()
}

/// Start watching from what was `kept`; `report` hears every change of status,
/// and every change of a tally with the rows to show. A phone's link keeps its
/// key and the phone paired in `phone_dir`; a streaming app is waited for
/// when the user asks.
pub fn start(
    recognizer: Arc<Recognizer>,
    kept: Kept,
    phone_dir: PathBuf,
    report: impl Fn(&Status, Option<Update>) + Send + Sync + 'static,
) -> Watcher {
    start_observing(recognizer, kept, phone_dir, LiveState::new(), report)
}

/// Starts watching while publishing live frame/window/recognition metadata into `live`
/// and wiring on-demand frame readback for local HTTP MCP consumers.
pub fn start_observing(
    recognizer: Arc<Recognizer>,
    kept: Kept,
    phone_dir: PathBuf,
    live: LiveState,
    report: impl Fn(&Status, Option<Update>) + Send + Sync + 'static,
) -> Watcher {
    let board = Arc::new(Board {
        seen: Mutex::new((Seen::default(), None)),
        live,
        report: Box::new(report),
    });
    let latest = Arc::new(Latest::default());
    board.live.set_frame_source(Some(latest.clone()));
    let frames = Arc::new(AtomicU32::new(0));
    let phone = {
        let (latest, windowed, board) = (latest.clone(), latest.clone(), board.clone());
        let (live_frame, live_link) = (board.live.clone(), board.live.clone());
        Arc::new(Phone::new(
            phone_dir,
            latest.paused.clone(),
            move |frame| {
                if latest.due() {
                    live_frame.record_frame(FrameMeta {
                        source: CaptureSource::Phone,
                        origin: None,
                        size: frame.dimensions(),
                        in_front: false,
                        backend: CaptureBackend::Cpu,
                        frame_changed: true,
                        now: Instant::now(),
                    });
                    latest.put(frame);
                }
            },
            move |link| {
                let streaming = matches!(link, Link::Streaming { .. });
                on_external_stream(
                    &windowed,
                    &live_link,
                    CaptureSource::Phone,
                    &windowed.phone,
                    streaming,
                );
                board.update(|seen| seen.phone = streaming);
                board.changed(Update::Phone(link.clone()));
            },
        ))
    };
    let watcher = Watcher {
        board: board.clone(),
        latest: latest.clone(),
        phone: phone.clone(),
        cast: receiver(&latest, &board, &board.live),
    };

    // The reader: the newest frame into the tally.
    {
        let (board, latest, frames) = (board.clone(), latest.clone(), frames.clone());
        thread::spawn(move || {
            let mut read = Read::seeded(kept);
            loop {
                let (item, resync, overlay_resync) = latest.take();
                // Paused, frames are taken and dropped unread; clear cached reading so resume
                // reloads the live screen instead of replaying stale state.
                if latest.is_paused() {
                    read.clear_last_reading();
                    read.clear_active_overlays(&board);
                    #[cfg(windows)]
                    read.shrink_idle_buffers(&latest.gpu);
                    latest.mark_resync();
                    latest.force_rest();
                    continue;
                }
                if overlay_resync {
                    read.handle_resync(&board);
                }
                let activity = match item {
                    WorkItem::Cpu(shot) => {
                        let (reads, place) = read.frame(&recognizer, &board, &frames, &shot);
                        Some((reads || is_active_place(place) || read.has_overlay(), true))
                    }
                    #[cfg(windows)]
                    WorkItem::GpuIncoming => {
                        read.gpu_incoming(&recognizer, &board, &frames, &latest.gpu, resync)
                    }
                };
                let _ = resync;
                if let Some((active, frame_changed)) = activity {
                    latest.note_frame(active, frame_changed);
                }
            }
        });
    }

    phone.start();
    // The watcher: the game's window into a capture, and the frame rate.
    #[cfg(windows)]
    thread::spawn(move || window::look(&board, &latest, &board.live, &frames));
    #[cfg(not(windows))]
    board.update(|seen| seen.game = Game::NoSource);
    watcher
}

/// Updates external stream ownership (`Phone` or `Cast`) and triggers resync/teardown only on
/// an actual active-to-inactive disconnect so idle `Searching` / `Waiting` ticks never disturb
/// PC capture or active `ListVisit` overlay counters.
fn on_external_stream(
    latest: &Latest,
    live: &LiveState,
    source: CaptureSource,
    flag: &AtomicBool,
    active: bool,
) {
    let was_active = flag.swap(active, Ordering::Relaxed);
    if active {
        live.note_source_found(source, None, None, false);
    } else if was_active {
        *latest
            .last_cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        latest.mark_resync();
        live.note_source_gone(source);
    }
}

/// Waits for a streaming app, its frames read as a phone's.
fn receiver(latest: &Arc<Latest>, board: &Arc<Board>, live: &LiveState) -> Receiver {
    let (latest, windowed, board) = (latest.clone(), latest.clone(), board.clone());
    let (live_frame, live_cast) = (live.clone(), live.clone());
    Receiver::new(
        move |frame| {
            if latest.due() {
                live_frame.record_frame(FrameMeta {
                    source: CaptureSource::Cast,
                    origin: None,
                    size: frame.dimensions(),
                    in_front: false,
                    backend: CaptureBackend::Cpu,
                    frame_changed: true,
                    now: Instant::now(),
                });
                latest.put(frame);
            }
        },
        move |cast| {
            let receiving = matches!(cast, Cast::Receiving { .. });
            on_external_stream(
                &windowed,
                &live_cast,
                CaptureSource::Cast,
                &windowed.cast,
                receiving,
            );
            board.update(|seen| seen.cast = receiving);
            board.changed(Update::Cast(cast.clone()));
        },
    )
}

/// Consecutive non-target frames before shrinking full-frame readback buffers back to strip size.
#[cfg(windows)]
const IDLE_SHRINK_FRAMES: u32 = 5;

/// Metadata returned alongside the top-bar probe strip from a locked GPU fetch.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct GpuProbe {
    width: u32,
    height: u32,
    norm_w: u32,
    norm_h: u32,
    mode: gpu::FilterMode,
    strip_h: u32,
    has_shop: bool,
    frame_changed: bool,
}

/// Result of the single locked GPU diff + readback step on the reader thread.
#[cfg(windows)]
enum GpuFetch {
    None,
    Skip,
    StillRepeat,
    TooSmall,
    DirectFull {
        norm_w: u32,
        norm_h: u32,
        frame_changed: bool,
    },
    ProbeTopStrip(GpuProbe),
}

/// Cached reading from the latest evaluated frame for zero-readback `CONFIRM` repeats.
#[derive(Clone)]
struct LastReading {
    shown: Option<Shown>,
    place: Option<Place>,
    shop_view: Option<ShopView>,
    scrimmage: Option<ScrimmageSeen>,
    commission: Option<CommissionSeen>,
    mission: Option<MissionSeen>,
    bounty: Option<BountySeen>,
    schedule: Option<ScheduleSeen>,
    schedule_chosen: Option<ScheduleChosenSeen>,
    schedule_rooms: Option<ScheduleRoomsSeen>,
}

/// Overlay and `Place` state observed on a non-target frame.
#[derive(Default)]
struct NonTargetReading {
    place: Option<Place>,
    shop_view: Option<ShopView>,
    scrimmage: Option<ScrimmageSeen>,
    commission: Option<CommissionSeen>,
    mission: Option<MissionSeen>,
    bounty: Option<BountySeen>,
    schedule: Option<ScheduleSeen>,
    schedule_chosen: Option<ScheduleChosenSeen>,
    schedule_rooms: Option<ScheduleRoomsSeen>,
}

/// Per-visit accumulator of distinct confirmed-read and updated entry IDs while on a single
/// item or equipment list screen. Kept in sorted `Vec<i64>` slices (~8 KB max for 1,000 items,
/// freed to 0 B immediately upon leaving the screen).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListVisit {
    list: List,
    read_ids: Vec<i64>,
    updated_ids: Vec<i64>,
}

impl ListVisit {
    const fn new(list: List) -> Self {
        Self {
            list,
            read_ids: Vec::new(),
            updated_ids: Vec::new(),
        }
    }

    fn record_confirmed(&mut self, id: i64, updated: bool) {
        if let Err(pos) = self.read_ids.binary_search(&id) {
            self.read_ids.insert(pos, id);
        }
        if updated && let Err(pos) = self.updated_ids.binary_search(&id) {
            self.updated_ids.insert(pos, id);
        }
    }

    fn progress(&self) -> ListProgress {
        ListProgress {
            list: self.list,
            read: u32::try_from(self.read_ids.len()).unwrap_or(u32::MAX),
            updated: u32::try_from(self.updated_ids.len()).unwrap_or(u32::MAX),
        }
    }
}

/// What the reader has read so far.
struct Read {
    tallies: HashMap<List, Tally>,
    /// Active item/equipment list visit accumulator, reset to `None` on leaving the screen.
    list_visit: Option<ListVisit>,
    /// Last emitted item/equipment list progress overlay state (for static-frame deduplication).
    list_progress: Option<ListProgress>,
    roster: Roster,
    credits: Credits,
    /// When the credits were last read.
    credits_at: Option<Instant>,
    shelves: Shelves,
    place: Steady<Option<Place>>,
    /// Most recently published live shop card layout (for deduplicating static frames).
    last_shop_view: Option<ShopView>,
    /// Last emitted 学園交流会 (Scrimmage) overlay observation.
    scrimmage: Option<ScrimmageSeen>,
    /// Last emitted 特別依頼 (Special Commission) overlay observation.
    commission: Option<CommissionSeen>,
    /// Last emitted 任務 (Mission) overlay observation.
    mission: Option<MissionSeen>,
    /// Last emitted 指名手配 (Bounty) Location Select overlay observation.
    bounty: Option<BountySeen>,
    /// Last emitted スケジュール (Schedule) Location Select overlay observation.
    schedule: Option<ScheduleSeen>,
    /// Last emitted スケジュールを選択 (chosen schedule location) overlay observation.
    schedule_chosen: Option<ScheduleChosenSeen>,
    /// Last emitted 「すべてのスケジュール」 (All Schedules) room dialog overlay observation.
    schedule_rooms: Option<ScheduleRoomsSeen>,
    /// What tells a training or a purchase from one the lists may show already.
    ledger: Ledger,
    /// Last reading result kept for zero-readback repeat frames settling `CONFIRM`.
    last_reading: Option<LastReading>,
    /// Reader-side GPU diff/repeat convergence and pause/source resync state.
    #[cfg(windows)]
    gpu_sync: GpuSync,
    /// Single-sync full-frame fast path when consecutive frames stay on a target screen.
    #[cfg(windows)]
    fast_path: TargetFastPath,
    /// Whether the most recently evaluated GPU frame was active (target or overlay screen).
    #[cfg(windows)]
    last_was_active: bool,
    /// Whether the most recently evaluated GPU frame required a full-frame readback buffer.
    #[cfg(windows)]
    last_needed_full_frame: bool,
    /// Reusable pixel buffers for GPU ROI readbacks (zero per-frame heap allocation).
    #[cfg(windows)]
    strip_buf: Vec<u8>,
    #[cfg(windows)]
    room_buf: Vec<u8>,
    #[cfg(windows)]
    frame_buf: Vec<u8>,
    /// Consecutive non-target GPU frames that did not need full-frame readback.
    #[cfg(windows)]
    idle_frames: u32,
}

impl Read {
    fn seeded(kept: Kept) -> Self {
        Self {
            ledger: Ledger::default(),
            tallies: HashMap::from([
                (List::Items, Tally::seeded(kept.items.into_iter().collect())),
                (
                    List::Equipment,
                    Tally::seeded(kept.equipment.into_iter().collect()),
                ),
            ]),
            list_visit: None,
            list_progress: None,
            roster: Roster::seeded(kept.students),
            credits: Credits(Steady::new(kept.credits)),
            credits_at: None,
            place: Steady::new(None),
            last_shop_view: None,
            scrimmage: None,
            commission: None,
            mission: None,
            bounty: None,
            schedule: None,
            schedule_chosen: None,
            schedule_rooms: None,
            shelves: Shelves::seeded(kept.shops),
            last_reading: None,
            #[cfg(windows)]
            gpu_sync: GpuSync::default(),
            #[cfg(windows)]
            fast_path: TargetFastPath::default(),
            #[cfg(windows)]
            last_was_active: false,
            #[cfg(windows)]
            last_needed_full_frame: false,
            #[cfg(windows)]
            strip_buf: Vec::new(),
            #[cfg(windows)]
            room_buf: Vec::new(),
            #[cfg(windows)]
            frame_buf: Vec::new(),
            #[cfg(windows)]
            idle_frames: 0,
        }
    }

    /// Releases full-frame CPU and GPU staging buffers when resting or paused.
    #[cfg(windows)]
    fn shrink_idle_buffers(&mut self, gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>) {
        if !self.frame_buf.is_empty() || self.frame_buf.capacity() > 0 {
            self.frame_buf = Vec::new();
        }
        let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pipe) = guard.as_mut() {
            pipe.shrink_roi();
        }
    }

    /// Takes a frame's reading of student `id`: whether what is known of the students
    /// changed, and the lists whose counts the training seen took from (see `ledger`).
    fn student(
        &mut self,
        recognizer: &Recognizer,
        id: i64,
        training: Training,
    ) -> (bool, Vec<List>) {
        let before = self.roster.students().get(&id).copied();
        self.ledger.student(id, before.as_ref(), &training);
        if !self.roster.observe(id, training) {
            return (false, Vec::new());
        }
        let after = self.roster.students().get(&id).copied();
        let lists = [&List::Items, &List::Equipment];
        let (Some(before), Some(after), [Some(items), Some(equipment)]) =
            (before, after, self.tallies.get_disjoint_mut(lists))
        else {
            return (true, Vec::new());
        };
        let parts = self.ledger.trained(id, &before, &after);
        recognizer.charge(id, (&before, &after), &parts, items, equipment);
        let mut lists: Vec<List> = parts.into_iter().map(ledger::list_of).collect();
        lists.dedup();
        (true, lists)
    }

    /// Takes a frame of a shop at local time `now`: whether a shelf changed, and the
    /// lists the purchases seen were counted into (see `ledger`).
    fn shop(&mut self, recognizer: &Recognizer, seen: &ShopSeen, now: &str) -> (bool, Vec<List>) {
        let known = self.shelves.shelves().get(seen.shop);
        let known = known.map_or(&[][..], |shelf| &shelf.offers);
        self.ledger.offers(seen.shop, known, &seen.offers);
        let changed = self.shelves.observe(seen, now);
        let mut lists = Vec::new();
        for &(shop, good, coin, times) in self.shelves.bought_now() {
            let offer = seen.offers.iter().find(|o| (o.id, o.coin) == (good, coin));
            let Some((list, id, each)) = offer.and_then(|o| recognizer.purchase(shop, o)) else {
                continue;
            };
            if self.ledger.bought(shop, good, coin, list) {
                let gained = i64::from(times) * i64::from(each);
                self.tallies.entry(list).or_default().shift(id, gained);
                lists.push(list);
            }
        }
        lists.dedup();
        (changed, lists)
    }

    /// Tells `board` the counts of `list`, and with the item list the shops, which show
    /// the coins held as the item list counts them.
    fn tell_list(&self, recognizer: &Recognizer, board: &Board, list: List) {
        let Some(tally) = self.tallies.get(&list) else {
            return;
        };
        board.changed(Update::List(list, recognizer.rows(list, tally)));
        if list == List::Items {
            let rows = recognizer.shop_rows(self.shelves.shelves(), tally.counts());
            board.changed(Update::Shops(rows));
        }
    }

    /// Reads `shot` into what is read, telling `board` what it shows and
    /// what changed; `frames` counts the frames read. Returns `(reads, place)`.
    fn frame(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        shot: &RgbImage,
    ) -> (bool, Option<Place>) {
        if screen::too_small(shot) {
            self.last_reading = None;
            self.clear_active_overlays(board);
            board.live.record_reading(
                None,
                None,
                RecognitionDiagnostics {
                    last_read_kind: "too_small",
                    ..Default::default()
                },
            );
            board.update(|seen| seen.sight = Sight::TooSmall);
            return (false, None);
        }
        // A phone's frame as the game lays it out (a window's as it is).
        let shot = screen::normalize(shot);
        self.read_normalized(recognizer, board, frames, &shot)
    }

    /// Reads an already-normalized frame and applies its observations.
    fn read_normalized(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        shot: &RgbImage,
    ) -> (bool, Option<Place>) {
        let read = recognizer.read_frame(shot);
        if credits_due(&mut self.credits_at, Instant::now())
            && let Some(changed) = self.credits.observe(recognizer.read_credits(shot))
        {
            board.changed(Update::Credits(changed));
        }
        let non_target = match &read {
            Some(Shown::Shop(seen)) => NonTargetReading {
                place: Some(Place::Shop(seen.shop)),
                shop_view: Some(ShopView {
                    shop: seen.shop,
                    cards: seen.cards.clone(),
                }),
                ..Default::default()
            },
            Some(_) => NonTargetReading::default(),
            None => {
                if let Some(raw_title) = recognizer.read_title_raw(shot) {
                    Self::read_non_target_full(recognizer, raw_title, shot)
                } else {
                    let loc = recognizer.read_first_room(shot);
                    NonTargetReading {
                        place: loc.map(|l| Place::Schedule(l.school)),
                        schedule_rooms: loc
                            .and_then(|l| recognizer.read_schedule_rooms_for_location(shot, l)),
                        ..Default::default()
                    }
                }
            }
        };
        self.apply_reading(
            recognizer,
            board,
            frames,
            LastReading {
                shown: read,
                place: non_target.place,
                shop_view: non_target.shop_view,
                scrimmage: non_target.scrimmage,
                commission: non_target.commission,
                mission: non_target.mission,
                bounty: non_target.bounty,
                schedule: non_target.schedule,
                schedule_chosen: non_target.schedule_chosen,
                schedule_rooms: non_target.schedule_rooms,
            },
        )
    }

    /// Whether an overlay-only screen (Scrimmage, Special Commission, 任務, 指名手配, or
    /// スケジュール) is currently tracked, keeping active capture cadence (<= 30 fps) even when
    /// `place` is `None`.
    fn has_overlay(&self) -> bool {
        self.scrimmage.is_some()
            || self.commission.is_some()
            || self.mission.is_some()
            || self.bounty.is_some()
            || self.schedule.is_some()
            || self.schedule_chosen.is_some()
            || self.schedule_rooms.is_some()
    }

    /// Clears cached overlay deduplication state so the next frame re-emits active overlays
    /// (for example, after pause/resume or window reacquisition when `Core` cleared its live
    /// marks while the reader stayed parked in `Latest::take`).
    fn clear_overlay_dedup(&mut self) {
        self.list_progress = None;
        self.last_shop_view = None;
        self.scrimmage = None;
        self.commission = None;
        self.mission = None;
        self.bounty = None;
        self.schedule = None;
        self.schedule_chosen = None;
        self.schedule_rooms = None;
    }

    /// Clears any cached reading so subsequent repeat frames cannot replay stale data.
    fn clear_last_reading(&mut self) {
        self.last_reading = None;
        self.last_shop_view = None;
        #[cfg(windows)]
        {
            self.fast_path.reset();
            self.last_was_active = false;
            self.last_needed_full_frame = false;
        }
    }

    /// Advances the idle frame counter and shrinks full-frame buffers once `IDLE_SHRINK_FRAMES`
    /// consecutive non-full-frame GPU frames have elapsed.
    #[cfg(windows)]
    fn note_idle_gpu_frame(&mut self, gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>) {
        self.idle_frames = self.idle_frames.saturating_add(1);
        if self.idle_frames == IDLE_SHRINK_FRAMES {
            self.shrink_idle_buffers(gpu_slot);
        }
    }

    /// Runs consumer-side GPU diff and ROI/full readback inside a single `gpu_slot` lock.
    #[cfg(windows)]
    fn gpu_fetch_incoming(
        &mut self,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        frame_buf: &mut Vec<u8>,
        strip_buf: &mut Vec<u8>,
    ) -> GpuFetch {
        let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pipe) = guard.as_mut() else {
            self.fast_path.reset();
            return GpuFetch::None;
        };
        let Ok(diff) = pipe.consume_and_diff() else {
            *guard = None;
            self.gpu_sync.mark_resync();
            self.fast_path.reset();
            return GpuFetch::None;
        };
        let (frame_changed, dims) = match diff {
            Some(gpu::Ingest::Changed { width, height }) => (true, Some((width, height))),
            Some(gpu::Ingest::Unchanged) => (false, pipe.inspected_dimensions()),
            None if self.gpu_sync.need_resync => (false, pipe.inspected_dimensions()),
            None => return GpuFetch::None,
        };
        let (width, height) = match self.gpu_sync.next_action(frame_changed, dims, true) {
            GpuQueueAction::Skip => return GpuFetch::Skip,
            GpuQueueAction::StillRepeat => return GpuFetch::StillRepeat,
            GpuQueueAction::Changed { width, height } => (width, height),
        };
        // Window client areas have no black phone sidebars; reject too-small without GPU read.
        if width > height && screen::unit(width, height) * 16.0 / 9.0 < screen::SMALLEST {
            return GpuFetch::TooSmall;
        }
        let (norm_w, norm_h, mode) = gpu::normalize_plan(width, height);
        match self.fast_path.strategy() {
            GpuReadStrategy::DirectFull => {
                let ok = pipe
                    .read_roi_into((0, 0, width, height), (norm_w, norm_h), mode, frame_buf)
                    .is_ok();
                if ok {
                    GpuFetch::DirectFull {
                        norm_w,
                        norm_h,
                        frame_changed,
                    }
                } else {
                    GpuFetch::None
                }
            }
            GpuReadStrategy::ProbeTopStrip => {
                let norm_u = screen::unit(norm_w, norm_h);
                let strip_h = ((0.09 * norm_u).ceil() as u32).clamp(64, norm_h);
                let src_strip_h = ((strip_h as f32 * height as f32 / norm_h as f32).ceil() as u32)
                    .clamp(1, height);
                if let Ok(has_shop) = pipe.probe_top_strip_and_shop(
                    (0, 0, width, src_strip_h),
                    (norm_w, strip_h),
                    mode,
                    strip_buf,
                ) {
                    GpuFetch::ProbeTopStrip(GpuProbe {
                        width,
                        height,
                        norm_w,
                        norm_h,
                        mode,
                        strip_h,
                        has_shop,
                        frame_changed,
                    })
                } else {
                    GpuFetch::None
                }
            }
        }
    }

    /// Consumes a newly copied incoming GPU texture on the reader thread, runs the `< 0.2 ms`
    /// GPU diff against the last-inspected texture, and reads back either the full normalized
    /// frame directly (single-sync consecutive-target fast path) or the small top-bar probe.
    /// Returns `Some((active, frame_changed))` to update adaptive pacing, or `None` if no valid
    /// GPU frame exists.
    #[cfg(windows)]
    fn gpu_incoming(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        resync: bool,
    ) -> Option<(bool, bool)> {
        if resync {
            self.gpu_sync.mark_resync();
            self.fast_path.reset();
            self.last_reading = None;
        }
        let mut frame_buf = std::mem::take(&mut self.frame_buf);
        let mut strip_buf = std::mem::take(&mut self.strip_buf);
        let fetch = self.gpu_fetch_incoming(gpu_slot, &mut frame_buf, &mut strip_buf);
        match fetch {
            GpuFetch::None => {
                self.frame_buf = frame_buf;
                self.strip_buf = strip_buf;
                None
            }
            GpuFetch::Skip => {
                self.frame_buf = frame_buf;
                self.strip_buf = strip_buf;
                let active = self.last_was_active;
                if !active && !self.last_needed_full_frame {
                    self.note_idle_gpu_frame(gpu_slot);
                }
                Some((active, false))
            }
            GpuFetch::StillRepeat => {
                self.frame_buf = frame_buf;
                self.strip_buf = strip_buf;
                let (reads, place) = self.repeat_last(recognizer, board, frames);
                let active =
                    reads || is_active_place(place) || self.has_overlay() || self.last_was_active;
                if !active && !self.last_needed_full_frame {
                    self.note_idle_gpu_frame(gpu_slot);
                }
                Some((active, false))
            }
            GpuFetch::TooSmall => {
                self.frame_buf = frame_buf;
                self.strip_buf = strip_buf;
                self.clear_last_reading();
                self.clear_active_overlays(board);
                board.live.record_reading(
                    None,
                    None,
                    RecognitionDiagnostics {
                        last_read_kind: "too_small",
                        ..Default::default()
                    },
                );
                board.update(|seen| seen.sight = Sight::TooSmall);
                Some((false, false))
            }
            GpuFetch::DirectFull {
                norm_w,
                norm_h,
                frame_changed,
            } => {
                self.strip_buf = strip_buf;
                if frame_changed {
                    board.live.record_changed_frame();
                }
                let shot = RgbImage::from_raw(norm_w, norm_h, frame_buf)?;
                let (reads, place) = self.read_normalized(recognizer, board, frames, &shot);
                self.frame_buf = shot.into_raw();
                self.fast_path.record(reads);
                let active = reads || is_active_place(place) || self.has_overlay();
                self.last_was_active = active;
                self.last_needed_full_frame = reads;
                if reads {
                    self.idle_frames = 0;
                } else {
                    self.note_idle_gpu_frame(gpu_slot);
                }
                Some((active, frame_changed))
            }
            GpuFetch::ProbeTopStrip(probe) => {
                self.frame_buf = frame_buf;
                if probe.frame_changed {
                    board.live.record_changed_frame();
                }
                let top_strip = RgbImage::from_raw(probe.norm_w, probe.strip_h, strip_buf)?;
                let active =
                    self.gpu_process_probe(recognizer, board, frames, gpu_slot, top_strip, probe);
                Some((active, probe.frame_changed))
            }
        }
    }

    /// Evaluates a top-bar probe strip and dispatches either full-frame target reading or
    /// low-bandwidth non-target place detection.
    #[cfg(windows)]
    fn gpu_process_probe(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        top_strip: RgbImage,
        probe: GpuProbe,
    ) -> bool {
        if probe.has_shop || recognizer.top_strip_is_target(&top_strip) {
            self.idle_frames = 0;
            self.strip_buf = top_strip.into_raw();
            let (reads, place) = self.gpu_read_full_normalized(
                recognizer,
                board,
                frames,
                gpu_slot,
                (probe.width, probe.height),
                (probe.norm_w, probe.norm_h, probe.mode),
            );
            self.fast_path.record(reads);
            let active = reads || is_active_place(place);
            self.last_was_active = active;
            self.last_needed_full_frame = reads;
            return active;
        }

        // Non-target screen: read credits and raw title directly from the top-bar strip.
        if credits_due(&mut self.credits_at, Instant::now())
            && let Some(changed) = self.credits.observe(recognizer.read_credits(&top_strip))
        {
            board.changed(Update::Credits(changed));
        }
        let raw_title = recognizer.read_title_raw(&top_strip);
        self.strip_buf = top_strip.into_raw();

        let non_target = self.gpu_non_target_place(
            recognizer,
            gpu_slot,
            raw_title,
            (probe.width, probe.height),
            (probe.norm_w, probe.norm_h, probe.mode),
        );
        let needs_full = matches!(
            raw_title,
            Some(
                mission::TITLE
                    | "ショップ"
                    | schedule::CHOSEN
                    | schedule::TITLE
                    | scrimmage::TITLE
                    | commission::TITLE
                    | bounty::TITLE
            )
        ) || non_target.schedule_rooms.is_some();
        self.last_needed_full_frame = needs_full;
        if needs_full {
            self.idle_frames = 0;
        } else {
            self.note_idle_gpu_frame(gpu_slot);
        }
        self.fast_path.record(false);
        let (reads, place) = self.apply_reading(
            recognizer,
            board,
            frames,
            LastReading {
                shown: None,
                place: non_target.place,
                shop_view: non_target.shop_view,
                scrimmage: non_target.scrimmage,
                commission: non_target.commission,
                mission: non_target.mission,
                bounty: non_target.bounty,
                schedule: non_target.schedule,
                schedule_chosen: non_target.schedule_chosen,
                schedule_rooms: non_target.schedule_rooms,
            },
        );
        let active = reads
            || is_active_place(place)
            || self.has_overlay()
            || matches!(raw_title, Some(mission::TITLE | "ショップ"));
        self.last_was_active = active;
        active
    }

    /// Reads non-target overlay and `Place` state from a normalized full frame for screens whose
    /// details sit below the top bar.
    fn read_non_target_full(
        recognizer: &Recognizer,
        raw_title: &'static str,
        shot: &RgbImage,
    ) -> NonTargetReading {
        match raw_title {
            scrimmage::TITLE => NonTargetReading {
                place: Some(Place::Screen(scrimmage::TITLE)),
                scrimmage: recognizer.read_scrimmage_after_title(shot),
                ..Default::default()
            },
            commission::TITLE => NonTargetReading {
                place: Some(Place::Screen(commission::TITLE)),
                commission: recognizer.read_commission_after_title(shot),
                ..Default::default()
            },
            mission::TITLE => NonTargetReading {
                place: recognizer
                    .read_title_after_raw(shot, raw_title)
                    .map(Place::Screen),
                mission: recognizer.read_mission_after_title(shot),
                ..Default::default()
            },
            bounty::TITLE => NonTargetReading {
                place: Some(Place::Screen(bounty::TITLE)),
                bounty: recognizer.read_bounty_after_title(shot),
                ..Default::default()
            },
            schedule::TITLE => NonTargetReading {
                place: Some(Place::Screen(schedule::TITLE)),
                schedule: recognizer.read_schedule_list_after_title(shot),
                ..Default::default()
            },
            schedule::CHOSEN => {
                let loc = recognizer.read_location(shot);
                let place = Some(Place::Schedule(loc.and_then(|l| l.school)));
                let schedule_chosen =
                    loc.and_then(|l| recognizer.read_schedule_chosen_for_location(shot, l));
                NonTargetReading {
                    place,
                    schedule_chosen,
                    ..Default::default()
                }
            }
            "ショップ" => {
                let screen = recognizer.read_title_after_raw(shot, raw_title);
                let shop_view = (screen == Some(crate::shop::ARENA_SCREEN)).then(|| ShopView {
                    shop: crate::shop::ARENA_SCREEN,
                    cards: recognizer.read_arena_shop_cards(shot),
                });
                NonTargetReading {
                    place: screen.map(Place::Screen),
                    shop_view,
                    ..Default::default()
                }
            }
            _ => NonTargetReading {
                place: recognizer
                    .read_title_after_raw(shot, raw_title)
                    .map(Place::Screen),
                ..Default::default()
            },
        }
    }

    /// Resolves `Place` (plus scrimmage/commission/mission/bounty/schedule overlay state) on a
    /// non-target GPU frame without full-frame readback whenever possible.
    #[cfg(windows)]
    fn gpu_non_target_place(
        &mut self,
        recognizer: &Recognizer,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        raw_title: Option<&'static str>,
        (width, height): (u32, u32),
        (norm_w, norm_h, mode): (u32, u32, gpu::FilterMode),
    ) -> NonTargetReading {
        match raw_title {
            Some(
                title @ (mission::TITLE
                | "ショップ"
                | schedule::CHOSEN
                | schedule::TITLE
                | scrimmage::TITLE
                | commission::TITLE
                | bounty::TITLE),
            ) => {
                // Transition or overlay screens whose details lie below the top bar.
                let mut frame_buf = std::mem::take(&mut self.frame_buf);
                let ok = {
                    let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.as_mut().is_some_and(|pipe| {
                        pipe.inspected_dimensions() == Some((width, height))
                            && pipe
                                .read_roi_into(
                                    (0, 0, width, height),
                                    (norm_w, norm_h),
                                    mode,
                                    &mut frame_buf,
                                )
                                .is_ok()
                    })
                };
                if !ok {
                    self.frame_buf = frame_buf;
                    return NonTargetReading::default();
                }
                let Some(shot) = RgbImage::from_raw(norm_w, norm_h, frame_buf) else {
                    return NonTargetReading::default();
                };
                let reading = Self::read_non_target_full(recognizer, title, &shot);
                self.frame_buf = shot.into_raw();
                reading
            }
            Some(name) => NonTargetReading {
                place: Some(Place::Screen(name)),
                ..Default::default()
            },
            None => {
                let loc = self.gpu_read_schedule_room(
                    recognizer,
                    gpu_slot,
                    (width, height),
                    (norm_w, norm_h, mode),
                );
                let place = loc.map(|l| Place::Schedule(l.school));
                let schedule_rooms = loc.and_then(|location| {
                    self.gpu_read_schedule_rooms_dialog(
                        recognizer,
                        gpu_slot,
                        location,
                        (width, height),
                        (norm_w, norm_h, mode),
                    )
                });
                NonTargetReading {
                    place,
                    schedule_rooms,
                    ..Default::default()
                }
            }
        }
    }

    /// Reads ONLY the small schedule dialog `ROOM_AREA` ROI (~100 KB) instead of the full frame.
    #[cfg(windows)]
    fn gpu_read_schedule_room(
        &mut self,
        recognizer: &Recognizer,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        (width, height): (u32, u32),
        (norm_w, norm_h, mode): (u32, u32, gpu::FilterMode),
    ) -> Option<&'static schedule::Location> {
        let norm_u = screen::unit(norm_w, norm_h);
        let origin = schedule::ROOM_AREA.anchor.origin(norm_h, norm_u);
        let rx0 = (schedule::ROOM_AREA.x.0 * norm_u) as u32;
        let rx1 = (schedule::ROOM_AREA.x.1 * norm_u) as u32;
        let ry0 = (origin + schedule::ROOM_AREA.y.0 * norm_u) as u32;
        let ry1 = (origin + schedule::ROOM_AREA.y.1 * norm_u) as u32;
        let (rw, rh) = (rx1.saturating_sub(rx0), ry1.saturating_sub(ry0));
        if rw == 0 || rh == 0 || rx1 > norm_w || ry1 > norm_h {
            return None;
        }
        let sx = (rx0 as f32 * width as f32 / norm_w as f32).floor() as u32;
        let sy = (ry0 as f32 * height as f32 / norm_h as f32).floor() as u32;
        let sw = ((rw as f32 * width as f32 / norm_w as f32).ceil() as u32)
            .clamp(1, width.saturating_sub(sx));
        let sh = ((rh as f32 * height as f32 / norm_h as f32).ceil() as u32)
            .clamp(1, height.saturating_sub(sy));
        let mut room_buf = std::mem::take(&mut self.room_buf);
        let ok = {
            let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
            guard.as_mut().is_some_and(|pipe| {
                pipe.inspected_dimensions() == Some((width, height))
                    && pipe
                        .read_roi_into((sx, sy, sw, sh), (rw, rh), mode, &mut room_buf)
                        .is_ok()
            })
        };
        if !ok {
            self.room_buf = room_buf;
            return None;
        }
        let crop = RgbImage::from_raw(rw, rh, room_buf)?;
        let loc = recognizer.read_first_room_in_crop(&crop, (norm_w, norm_h));
        self.room_buf = crop.into_raw();
        loc
    }

    /// Reads the normalized full frame to verify the 「すべてのスケジュール」 modal header and
    /// detect present room card slots after `gpu_read_schedule_room` already matched `location`.
    #[cfg(windows)]
    fn gpu_read_schedule_rooms_dialog(
        &mut self,
        recognizer: &Recognizer,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        location: &'static schedule::Location,
        (width, height): (u32, u32),
        (norm_w, norm_h, mode): (u32, u32, gpu::FilterMode),
    ) -> Option<ScheduleRoomsSeen> {
        let mut frame_buf = std::mem::take(&mut self.frame_buf);
        let ok = {
            let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
            guard.as_mut().is_some_and(|pipe| {
                pipe.inspected_dimensions() == Some((width, height))
                    && pipe
                        .read_roi_into(
                            (0, 0, width, height),
                            (norm_w, norm_h),
                            mode,
                            &mut frame_buf,
                        )
                        .is_ok()
            })
        };
        if !ok {
            self.frame_buf = frame_buf;
            return None;
        }
        let shot = RgbImage::from_raw(norm_w, norm_h, frame_buf)?;
        let seen = recognizer.read_schedule_rooms_for_location(&shot, location);
        self.frame_buf = shot.into_raw();
        seen
    }

    #[cfg(windows)]
    fn gpu_read_full_normalized(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        (width, height): (u32, u32),
        (norm_w, norm_h, mode): (u32, u32, gpu::FilterMode),
    ) -> (bool, Option<Place>) {
        let mut frame_buf = std::mem::take(&mut self.frame_buf);
        let ok = {
            let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
            guard.as_mut().is_some_and(|pipe| {
                pipe.inspected_dimensions() == Some((width, height))
                    && pipe
                        .read_roi_into(
                            (0, 0, width, height),
                            (norm_w, norm_h),
                            mode,
                            &mut frame_buf,
                        )
                        .is_ok()
            })
        };
        if !ok {
            self.frame_buf = frame_buf;
            return (false, None);
        }
        let Some(shot) = RgbImage::from_raw(norm_w, norm_h, frame_buf) else {
            return (false, None);
        };
        let result = self.read_normalized(recognizer, board, frames, &shot);
        self.frame_buf = shot.into_raw();
        result
    }

    /// Emits `Update::Scrimmage` only when the observed scrimmage screen or ticket count changes,
    /// so non-scrimmage frames never clobber other screens' overlay marks.
    fn observe_scrimmage(&mut self, board: &Board, seen: Option<ScrimmageSeen>) {
        if self.scrimmage != seen {
            self.scrimmage.clone_from(&seen);
            board.changed(Update::Scrimmage(seen));
        }
    }

    /// Emits `Update::Commission` only when the observed special commission screen changes,
    /// so non-commission frames never clobber other screens' overlay marks.
    fn observe_commission(&mut self, board: &Board, seen: Option<CommissionSeen>) {
        if self.commission != seen {
            self.commission.clone_from(&seen);
            board.changed(Update::Commission(seen));
        }
    }

    /// Emits `Update::Mission` only when the observed 任務 screen state changes (area, tab, or
    /// scrolled stage positions), avoiding redundant overlay refreshes on static frames.
    fn observe_mission(&mut self, board: &Board, seen: Option<MissionSeen>) {
        if self.mission != seen {
            self.mission.clone_from(&seen);
            board.changed(Update::Mission(seen));
        }
    }

    /// Emits `Update::Bounty` only when the observed 指名手配 Location Select state changes,
    /// avoiding redundant overlay refreshes on static frames.
    fn observe_bounty(&mut self, board: &Board, seen: Option<BountySeen>) {
        if self.bounty != seen {
            self.bounty.clone_from(&seen);
            board.changed(Update::Bounty(seen));
        }
    }

    /// Emits `Update::Schedule` only when the observed スケジュール Location Select state changes,
    /// avoiding redundant overlay refreshes on static frames.
    fn observe_schedule(&mut self, board: &Board, seen: Option<ScheduleSeen>) {
        if self.schedule != seen {
            self.schedule.clone_from(&seen);
            board.changed(Update::Schedule(seen));
        }
    }

    /// Emits `Update::ScheduleChosen` only when the observed スケジュールを選択 screen state
    /// changes, avoiding redundant overlay refreshes on static frames.
    fn observe_schedule_chosen(&mut self, board: &Board, seen: Option<ScheduleChosenSeen>) {
        if self.schedule_chosen != seen {
            self.schedule_chosen.clone_from(&seen);
            board.changed(Update::ScheduleChosen(seen));
        }
    }

    /// Emits `Update::ScheduleRooms` only when the observed 「すべてのスケジュール」 dialog state
    /// changes, avoiding redundant overlay refreshes on static frames.
    fn observe_schedule_rooms(&mut self, board: &Board, seen: Option<ScheduleRoomsSeen>) {
        if self.schedule_rooms != seen {
            self.schedule_rooms.clone_from(&seen);
            board.changed(Update::ScheduleRooms(seen));
        }
    }

    /// Emits `Update::ListProgress` only when the active item/equipment list visit progress
    /// changes, avoiding redundant overlay refreshes on static frames.
    fn observe_list_progress(&mut self, board: &Board, progress: Option<ListProgress>) {
        if self.list_progress != progress {
            self.list_progress = progress;
            board.changed(Update::ListProgress(progress));
        }
    }

    /// Resets the current item/equipment list visit accumulator, releases temporary streak
    /// tables, and hides the list progress overlay upon leaving a list screen.
    fn leave_list(&mut self, board: &Board) {
        if let Some(prev) = self.list_visit.take()
            && let Some(tally) = self.tallies.get_mut(&prev.list)
        {
            tally.clear_streaks();
        }
        self.observe_list_progress(board, None);
    }

    /// Clears cached reading, unfinished confirmation streaks across list/student/shop trackers,
    /// and overlay deduplication state after pause/resume, window reacquisition, or stream
    /// reconnect (`overlay_resync`).
    fn handle_resync(&mut self, board: &Board) {
        self.clear_last_reading();
        self.leave_list(board);
        self.roster.clear_streak();
        self.shelves.clear_streaks();
        self.clear_overlay_dedup();
    }

    /// Clears all live overlay observations and resets any active list visit (used on pause or
    /// `TooSmall`).
    fn clear_active_overlays(&mut self, board: &Board) {
        self.leave_list(board);
        self.roster.clear_streak();
        self.shelves.clear_streaks();
        self.observe_scrimmage(board, None);
        self.observe_commission(board, None);
        self.observe_mission(board, None);
        self.observe_bounty(board, None);
        self.observe_schedule(board, None);
        self.observe_schedule_chosen(board, None);
        self.observe_schedule_rooms(board, None);
    }

    /// Replays the cached reading for an unchanged GPU frame so `CONFIRM` settles without
    /// GPU readback or recognition work.
    #[cfg(windows)]
    fn repeat_last(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
    ) -> (bool, Option<Place>) {
        let Some(last) = self.last_reading.clone() else {
            return (false, None);
        };
        self.apply_reading(recognizer, board, frames, last)
    }

    fn apply_reading(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        reading: LastReading,
    ) -> (bool, Option<Place>) {
        self.last_reading = Some(reading.clone());
        let LastReading {
            shown: read,
            place,
            shop_view,
            scrimmage,
            commission,
            mission,
            bounty,
            schedule,
            schedule_chosen,
            schedule_rooms,
        } = reading;
        let reads = read.is_some();
        frames.fetch_add(1, Ordering::Relaxed);
        if let Some(next_place) = self.place.observe(place) {
            if !matches!(
                next_place,
                Some(Place::Shop(_) | Place::Screen(crate::shop::ARENA_SCREEN))
            ) {
                self.last_shop_view = None;
            }
            board.changed(Update::Place(next_place));
        }
        if let Some(shop_view) = shop_view
            && self.last_shop_view.as_ref() != Some(&shop_view)
        {
            self.last_shop_view = Some(shop_view.clone());
            board.changed(Update::ShopView(shop_view));
        }
        self.observe_scrimmage(board, scrimmage);
        self.observe_commission(board, commission);
        self.observe_mission(board, mission);
        self.observe_bounty(board, bounty);
        self.observe_schedule(board, schedule);
        self.observe_schedule_chosen(board, schedule_chosen);
        self.observe_schedule_rooms(board, schedule_rooms);
        let (screen, diagnostics) = diagnostics_of(read.as_ref());
        board.live.record_reading(screen, place, diagnostics);
        board.update(|seen| {
            seen.sight = screen.map_or(Sight::Other, Sight::Screen);
        });
        self.ledger.frame();
        match read {
            Some(Shown::List(list, cells, start)) => {
                self.roster.clear_streak();
                self.shelves.clear_streaks();
                if self.list_visit.as_ref().is_some_and(|v| v.list != list) {
                    self.leave_list(board);
                }
                self.ledger.listed(list);
                let visit = self.list_visit.get_or_insert_with(|| ListVisit::new(list));
                let tally = self.tallies.entry(list).or_default();
                let gone = recognizer
                    .catalog(list)
                    .gaps(&cells, start, |id| tally.held(id));
                let changed = tally.observe_with(&cells, &gone, |id, updated| {
                    visit.record_confirmed(id, updated);
                });
                let progress = visit.progress();
                self.observe_list_progress(board, Some(progress));
                if changed {
                    self.tell_list(recognizer, board, list);
                }
            }
            Some(Shown::Student(Some(id), training)) => {
                self.leave_list(board);
                self.shelves.clear_streaks();
                let (changed, lists) = self.student(recognizer, id, training);
                if changed {
                    let rows = student_rows(recognizer, self.roster.students());
                    board.changed(Update::Students(rows));
                }
                for list in lists {
                    self.tell_list(recognizer, board, list);
                }
            }
            Some(Shown::Shop(seen)) => {
                self.leave_list(board);
                self.roster.clear_streak();
                let (changed, lists) = self.shop(recognizer, &seen, &now());
                // The item list and the shops are told below, with the coins.
                if lists.contains(&List::Equipment) {
                    self.tell_list(recognizer, board, List::Equipment);
                }
                let bought = lists.contains(&List::Items);
                let items = self.tallies.entry(List::Items).or_default();
                shop_seen(recognizer, &self.shelves, items, board, (changed, bought));
            }
            _ => {
                self.leave_list(board);
                self.roster.clear_streak();
                self.shelves.clear_streaks();
            }
        }
        (reads, place)
    }
}

fn diagnostics_of(read: Option<&Shown>) -> (Option<Screen>, RecognitionDiagnostics) {
    match read {
        Some(Shown::List(list, cells, _)) => {
            let (screen, kind) = match list {
                List::Items => (Screen::Items, "items"),
                List::Equipment => (Screen::Equipment, "equipment"),
            };
            (
                Some(screen),
                RecognitionDiagnostics {
                    last_read_kind: kind,
                    last_list_cells: Some(cells.len()),
                    last_list_identified: Some(cells.iter().filter(|c| c.id.is_some()).count()),
                    last_list_counted: Some(cells.iter().filter(|c| c.quantity.is_some()).count()),
                    ..Default::default()
                },
            )
        }
        Some(Shown::Student(id, _)) => (
            Some(Screen::Students),
            RecognitionDiagnostics {
                last_read_kind: "student",
                last_student_id: *id,
                ..Default::default()
            },
        ),
        Some(Shown::Shop(seen)) => (
            Some(Screen::Shops),
            RecognitionDiagnostics {
                last_read_kind: "shop",
                last_shop_name: Some(seen.shop),
                last_shop_offers: Some(seen.offers.len()),
                ..Default::default()
            },
        ),
        None => (
            None,
            RecognitionDiagnostics {
                last_read_kind: "other",
                ..Default::default()
            },
        ),
    }
}

/// The watcher as the window controls it: its reading paused or not, the
/// link to a phone, and waiting for a streaming app.
pub struct Watcher {
    board: Arc<Board>,
    latest: Arc<Latest>,
    phone: Arc<Phone>,
    cast: Receiver,
}

impl Watcher {
    /// Pauses the reading, frames dropped unread, or resumes it.
    pub fn pause(&self, paused: bool) {
        self.latest.set_paused(paused);
        self.board.update(|seen| seen.paused = paused);
    }

    /// Reads back the latest captured game frame (client area, native resolution) on demand.
    /// Used by MCP screenshot tools without imposing per-frame CPU readback on live capture.
    pub fn latest_frame(&self) -> Option<RgbImage> {
        self.latest.latest_frame()
    }

    /// The link to a phone (see `android::Phone`).
    pub fn phone(&self) -> &Phone {
        &self.phone
    }

    /// Waiting for a streaming app (see `broadcast::Receiver`).
    pub fn cast(&self) -> &Receiver {
        &self.cast
    }
}

/// The client area `(left, top, width, height)` of a window's frame, `frame_width` pixels wide in
/// RGBA, as RGB rows. Sized up front and copied row by row: collected from per-byte iterators it
/// took 22 to 28 ms a frame of 2372×1372 (2026-11-07), most of the capture thread's time.
pub fn client_rgb(
    frame: &[u8],
    frame_width: u32,
    (left, top, width, height): (u32, u32, u32, u32),
) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in top..top + height {
        let row = (y * frame_width + left) as usize * 4;
        for pixel in frame[row..row + width as usize * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&pixel[..3]);
        }
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::{Game, Place, Screen, Seen, Sight, Status, Steady, client_rgb, status};

    /// The window's frame, 4×3 here, gives the client area (the 2×2 from (1, 1)) as RGB rows.
    #[test]
    fn the_client_area_comes_out_as_rgb_rows() {
        let pixel = |i: u8| [i, 100 + i, 200 - i, 255];
        let frame: Vec<u8> = (0..12).flat_map(pixel).collect();
        let rgb = client_rgb(&frame, 4, (1, 1, 2, 2));
        let wanted: Vec<u8> = [5, 6, 9, 10]
            .into_iter()
            .flat_map(|i| pixel(i)[..3].to_vec())
            .collect();
        assert_eq!(rgb, wanted, "the client area's pixels, alpha dropped");
    }

    /// One game is read at a time: the phone's while its screen comes in, by
    /// ADB or from a streaming app.
    #[test]
    fn the_window_waits_while_a_phone_streams() {
        for cast in [false, true] {
            let latest = super::Latest::default();
            let source = if cast { &latest.cast } else { &latest.phone };
            source.store(true, std::sync::atomic::Ordering::Relaxed);
            latest.put_window(image::RgbImage::new(2, 1));
            latest.put(image::RgbImage::new(3, 1));
            match latest.take().0 {
                super::WorkItem::Cpu(img) => assert_eq!(img.width(), 3, "phone frame taken"),
                #[cfg(windows)]
                _ => panic!("expected CPU frame"),
            }
            source.store(false, std::sync::atomic::Ordering::Relaxed);
            latest.put_window(image::RgbImage::new(2, 1));
            match latest.take().0 {
                super::WorkItem::Cpu(img) => assert_eq!(img.width(), 2, "window frame taken"),
                #[cfg(windows)]
                _ => panic!("expected CPU frame"),
            }
        }
    }

    /// A coin used up counts none as its shop shows it, and stays so when the item list,
    /// read after, lacks it (the user's of 2026-11-12: 「ショップを開くと0と表示されますが、
    /// アイテムをスクロールすると?に戻ります」); opening the shop again tells it again, though
    /// the shelf is as it was.
    #[test]
    fn a_coin_used_up_counts_none_in_its_shop_and_after_the_item_list_is_read() {
        use crate::{
            Recognizer,
            quantity::Count,
            shop::{Seen, Shelves},
            tally::{CONFIRM, Tally},
        };
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let recognizer = Recognizer::load(&data).unwrap();
        let shop = "総力戦";
        let (left, right) = (
            recognizer.coin_item(shop, 0).unwrap(),
            recognizer.coin_item(shop, 1).unwrap(),
        );
        let seen = Seen {
            shop,
            offers: Vec::new(),
            held: vec![Some(0), Some(120)],
            cards: Vec::new(),
        };
        let (mut shelves, mut items) = (Shelves::default(), Tally::default());
        let held = |shelves: &Shelves, items: &Tally| -> Vec<Option<Count>> {
            let rows = recognizer.shop_rows(shelves.shelves(), items.counts());
            let mut coins = rows[0].coins.clone();
            coins.sort_by_key(|coin| coin.at);
            coins.iter().map(|coin| coin.held).collect()
        };
        for _ in 0..CONFIRM {
            shelves.observe(&seen, "2026-11-12 10:00:00");
        }
        assert!(super::take_coins(&recognizer, &shelves, &mut items));
        let both = vec![Some(Count::Exact(0)), Some(Count::Exact(120))];
        assert_eq!(held(&shelves, &items), both);
        // The item list shows the cards either side of the coin used up side by side.
        for _ in 0..CONFIRM {
            items.observe(&[], &[left]);
        }
        assert_eq!(held(&shelves, &items), both);
        // The list read otherwise meanwhile, the shop opened again counts as it shows.
        assert!(items.take(right, Count::Exact(7)));
        assert!(
            !shelves.observe(&seen, "2026-11-12 10:05:00"),
            "the shelf as it was"
        );
        assert!(super::take_coins(&recognizer, &shelves, &mut items));
        assert_eq!(held(&shelves, &items), both);
    }

    /// A student seen at ★3, then at ★4: the elephs the star took are counted out of the
    /// item list at once (the user's of 2026-11-15: 「神名文字がその分減っているはずなのに、まだ
    /// 減っていない数字を表示している」). With the item list shown between, it is not: the list
    /// may show the star's elephs gone already.
    #[test]
    fn a_star_seen_gained_takes_its_elephs_unless_the_item_list_was_shown_since() {
        use crate::{
            List, Recognizer,
            keep::Kept,
            quantity::Count,
            student::{Gear, Training},
            tally::CONFIRM,
        };
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let recognizer = Recognizer::load(&data).unwrap();
        let id = recognizer.students()[0].0;
        let star = |rarity| Training {
            level: Some(90),
            rarity: Some(rarity),
            bond: Some(20),
            skills: [Some(5), Some(10), Some(10), Some(10)],
            weapon: Some(None),
            equipment: [Some(Gear { tier: 10 }); 3],
            gear: Some(0),
            ability: [Some(0); 3],
        };
        for (list_shown, left) in [(false, 400), (true, 500)] {
            let mut read = super::Read::seeded(Kept {
                items: [(id, Count::Exact(500))].into(),
                students: [(id, star(3))].into(),
                ..Kept::default()
            });
            read.ledger.frame();
            assert_eq!(read.student(&recognizer, id, star(3)), (false, vec![]));
            if list_shown {
                read.ledger.frame();
                read.ledger.listed(List::Items);
            }
            let mut told = Vec::new();
            for _ in 0..CONFIRM {
                read.ledger.frame();
                told.push(read.student(&recognizer, id, star(4)));
            }
            let lists = if list_shown {
                vec![]
            } else {
                vec![List::Items]
            };
            assert_eq!(
                told.last(),
                Some(&(true, lists)),
                "list shown: {list_shown}"
            );
            let items = read.tallies[&List::Items].counts();
            assert_eq!(
                items.get(&id),
                Some(&Count::Exact(left)),
                "100 a star to ★4"
            );
        }
    }

    /// A good seen bought (its times left gone down by one) is counted into the
    /// item list at once, 5 fragments a purchase (the user's of 2026-11-15: 「陳列データが
    /// 売切れに変化してコインも減っている、なのにアイテムは増えていない」).
    #[test]
    fn a_good_seen_bought_is_counted_into_its_list() {
        use crate::{
            List, Recognizer,
            keep::Kept,
            quantity::Count,
            shop::{Offer, Seen},
            tally::CONFIRM,
        };
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let recognizer = Recognizer::load(&data).unwrap();
        let goods = recognizer.shop_goods();
        let fragments = goods.iter().find(|g| g.name == "神名のカケラ").unwrap().id;
        let seen = |left| Seen {
            shop: "熟達証書",
            offers: vec![Offer {
                id: fragments,
                coin: 0,
                left,
                price: None,
            }],
            held: vec![None],
            cards: Vec::new(),
        };
        let mut read = super::Read::seeded(Kept {
            items: [(fragments, Count::Exact(30))].into(),
            ..Kept::default()
        });
        let now = "2026-11-15 10:00:00";
        let shown = |read: &mut super::Read, left| {
            let mut told = Vec::new();
            for _ in 0..CONFIRM {
                read.ledger.frame();
                told = read.shop(&recognizer, &seen(left), now).1;
            }
            told
        };
        assert_eq!(shown(&mut read, 2), [], "an offer first seen");
        // Bought at once, the offer was never seen as it was known: not counted.
        let held = |read: &super::Read| read.tallies[&List::Items].counts()[&fragments];
        assert_eq!(shown(&mut read, 1), []);
        assert_eq!(held(&read), Count::Exact(30));
        // Seen as known, then bought.
        assert_eq!(shown(&mut read, 1), []);
        assert_eq!(shown(&mut read, 0), [List::Items]);
        assert_eq!(held(&read), Count::Exact(35), "5 fragments a purchase");
    }

    #[test]
    fn the_credits_are_taken_once_readings_agree_and_change() {
        let mut credits = super::Credits(Steady::new(Some(100)));
        let reads = [Some(250), None, Some(250), Some(250), Some(250), Some(250)];
        let taken: Vec<Option<u64>> = reads.into_iter().map(|r| credits.observe(r)).collect();
        assert_eq!(taken, [None, None, None, Some(250), None, None]);
        let again: Vec<Option<u64>> = [Some(300), Some(250), Some(250), Some(250)]
            .into_iter()
            .map(|r| credits.observe(r))
            .collect();
        assert_eq!(again, [None, None, None, None]);
    }

    /// Where the game is changes once frames agree on it, a shop or a screen
    /// or nowhere followed; a frame read otherwise now and then is no change.
    #[test]
    fn the_place_is_taken_once_readings_agree_and_change() {
        let (shop, title) = (
            Some(Place::Shop("総力戦")),
            Some(Place::Screen("学園交流会")),
        );
        let mut place = Steady::new(None);
        let mut taken = |reads: &[Option<Place>]| -> Vec<Option<Option<Place>>> {
            reads.iter().map(|&r| place.observe(r)).collect()
        };
        assert_eq!(
            taken(&[shop, shop, shop, shop]),
            [None, None, Some(shop), None]
        );
        assert_eq!(taken(&[None, shop, shop, shop]), [None, None, None, None]);
        assert_eq!(taken(&[None, None, None]), [None, None, Some(None)]);
        assert_eq!(taken(&[title, title, title]), [None, None, Some(title)]);
    }

    #[test]
    fn the_status_follows_the_game_and_the_screen() {
        let seen = |game, sight| Seen {
            game,
            sight,
            fps: 28.5,
            dropped: 4,
            paused: false,
            phone: false,
            cast: false,
        };
        let items = Sight::Screen(Screen::Items);
        assert_eq!(status(&seen(Game::Absent, items)), Status::NoGame);
        assert_eq!(
            status(&seen(Game::NoSource, Sight::Other)),
            Status::NoSource
        );
        assert_eq!(
            status(&seen(Game::Failed("denied".into()), Sight::Other)),
            Status::Failed {
                message: "denied".into()
            }
        );
        assert_eq!(
            status(&seen(Game::Captured, Sight::Other)),
            Status::OtherScreen
        );
        assert_eq!(
            status(&seen(Game::Captured, Sight::Screen(Screen::Students))),
            Status::Reading {
                list: Screen::Students,
                fps: 28.5,
                dropped: 4
            }
        );
        // A phone's screen coming in reads without the game's window.
        for game in [Game::Absent, Game::NoSource] {
            for phone in [
                Seen {
                    phone: true,
                    ..seen(game.clone(), Sight::Screen(Screen::Shops))
                },
                Seen {
                    cast: true,
                    ..seen(game.clone(), Sight::Screen(Screen::Shops))
                },
            ] {
                assert!(matches!(
                    status(&phone),
                    Status::Reading {
                        list: Screen::Shops,
                        ..
                    }
                ));
            }
        }
        // A screen too small to read is said so, whatever it shows.
        assert_eq!(
            status(&seen(Game::Captured, Sight::TooSmall)),
            Status::TooSmall
        );
        // Paused, whatever the game shows.
        for game in [Game::Captured, Game::Absent] {
            let paused = Seen {
                paused: true,
                ..seen(game, items)
            };
            assert_eq!(status(&paused), Status::Paused);
        }
    }

    /// Frames come every 10 ms: while active, the 33.35 ms cap accepts every 40 ms (25 fps <= 30 fps);
    /// while on a static target screen, every 180 ms (~5.5 fps); while resting, every 300 ms (~3.3 fps).
    #[test]
    fn frames_are_taken_slower_while_static_or_resting() {
        let start = std::time::Instant::now();
        let mut active = super::Pace::default();
        let active_taken: Vec<u64> = (0..20)
            .map(|n| n * 10)
            .filter(|&ms| active.due(start + std::time::Duration::from_millis(ms)))
            .collect();
        assert_eq!(
            active_taken,
            [0, 40, 80, 120, 160],
            "<= 30 fps cadence while actively reading"
        );

        let mut static_target = super::Pace::default();
        for _ in 0..super::STATIC_AFTER_FRAMES {
            static_target.note_frame(true, false);
        }
        let static_taken: Vec<u64> = (0..60)
            .map(|n| n * 10)
            .filter(|&ms| static_target.due(start + std::time::Duration::from_millis(ms)))
            .collect();
        assert_eq!(
            static_taken,
            [0, 180, 360, 540],
            "static target screen drops to STATIC_TARGET cadence"
        );

        let mut resting = super::Pace::default();
        resting.force_rest();
        let resting_taken: Vec<u64> = (0..100)
            .map(|n| n * 10)
            .filter(|&ms| resting.due(start + std::time::Duration::from_millis(ms)))
            .collect();
        assert_eq!(
            resting_taken,
            [0, 300, 600, 900],
            "resting cadence drops to RESTING while nothing reads"
        );
    }

    /// `Pace::is_due` is non-destructive so a skipped/contended frame never burns a pace window,
    /// and the 33.35 ms active interval caps both 60 Hz and 120 Hz streams strictly to <= 30 fps.
    #[test]
    fn pace_separates_due_check_from_commit_and_caps_streams_to_30fps() {
        use std::time::{Duration, Instant};

        let start = Instant::now();
        let mut pace = super::Pace::default();

        // Repeated non-destructive checks without commit must stay due.
        assert!(pace.is_due(start), "initial check is due");
        assert!(
            pace.is_due(start + Duration::from_millis(1)),
            "uncommitted check remains due at +1 ms"
        );
        assert!(
            pace.is_due(start + Duration::from_millis(5)),
            "uncommitted check remains due at +5 ms"
        );

        // Commit at 5 ms -> 33 ms later (38 ms) is not due, 34 ms later (39 ms) is due.
        pace.commit(start + Duration::from_millis(5));
        assert!(
            !pace.is_due(start + Duration::from_millis(38)),
            "33 ms after commit is gated"
        );
        assert!(
            pace.is_due(start + Duration::from_millis(39)),
            "34 ms after commit is due"
        );

        // 60 Hz VSync frames (~16.67 ms apart) cap strictly <= 30 fps.
        let mut hz60 = super::Pace::default();
        let frames_60hz = [0u64, 17, 34, 50, 68, 84, 102];
        let accepted_60: Vec<u64> = frames_60hz
            .into_iter()
            .filter(|&ms| {
                let t = start + Duration::from_millis(ms);
                if hz60.is_due(t) {
                    hz60.commit(t);
                    true
                } else {
                    false
                }
            })
            .collect();
        assert_eq!(
            accepted_60,
            [0, 34, 68, 102],
            "60 Hz stream caps strictly <= 30 fps"
        );

        // 120 Hz frames (~8.33 ms apart) cap strictly <= 30 fps.
        let mut hz120 = super::Pace::default();
        let frames_120hz = [0u64, 8, 17, 25, 34, 42, 50, 58, 68];
        let accepted_120: Vec<u64> = frames_120hz
            .into_iter()
            .filter(|&ms| hz120.due(start + Duration::from_millis(ms)))
            .collect();
        assert_eq!(
            accepted_120,
            [0, 34, 68],
            "120 Hz stream caps strictly <= 30 fps"
        );
    }

    /// `AdaptivePace` and `is_active_place` keep <= 30 fps across active target/overlay screens,
    /// throttle sustained static target screens to `StaticTarget`, throttle `OtherScreen` and
    /// background windows (`!in_front`) to `Resting`, and wake immediately on change, target
    /// recognition, or foreground recovery.
    #[test]
    fn adaptive_pace_handles_motion_static_target_other_screen_and_background_hysteresis() {
        use super::{
            AdaptivePace, PaceMode, Place, REST_AFTER_FRAMES, STATIC_AFTER_FRAMES, is_active_place,
        };

        for active_place in [
            Some(Place::Shop("総力戦")),
            Some(Place::Screen("学園交流会")),
            Some(Place::Screen("特別依頼")),
            Some(Place::Screen("任務 Normal")),
            Some(Place::Screen("指名手配")),
            Some(Place::Screen("ショップ: 通常アイテム")),
            Some(Place::Screen("スケジュール")),
            Some(Place::Schedule(Some("ゲヘナ"))),
            Some(Place::Schedule(None)),
        ] {
            assert!(
                is_active_place(active_place),
                "{active_place:?} must count as an active target/overlay place"
            );
        }
        assert!(
            !is_active_place(None),
            "unknown non-target screens are inactive"
        );

        let mut p = AdaptivePace::default();
        assert_eq!(p.mode(), PaceMode::Active, "starts in Active mode");

        // 1. Sustained static target screen enters StaticTarget at STATIC_AFTER_FRAMES and wakes
        //    immediately on the first pixel change.
        for i in 1..STATIC_AFTER_FRAMES {
            assert_eq!(
                p.observe(true, false),
                PaceMode::Active,
                "static target frame #{i} below threshold stays Active so CONFIRM settles fast"
            );
        }
        assert_eq!(
            p.observe(true, false),
            PaceMode::StaticTarget,
            "frame #{STATIC_AFTER_FRAMES} enters StaticTarget"
        );
        assert_eq!(
            p.observe(true, false),
            PaceMode::StaticTarget,
            "subsequent static target frames stay StaticTarget"
        );
        assert_eq!(
            p.observe(true, true),
            PaceMode::Active,
            "single changed frame on target screen wakes immediately to Active"
        );

        // 2. Leaving a StaticTarget screen wakes to Active during transition hysteresis before
        //    settling into Resting if the new screen is non-target.
        for _ in 0..STATIC_AFTER_FRAMES {
            p.observe(true, false);
        }
        assert_eq!(p.mode(), PaceMode::StaticTarget, "re-entered StaticTarget");
        assert_eq!(
            p.observe(false, true),
            PaceMode::Active,
            "leaving StaticTarget wakes to Active during transition"
        );

        // 3. Transient misses mid-scroll stay Active and reset on the next active frame.
        for _ in 0..3 {
            assert_eq!(
                p.observe(false, true),
                PaceMode::Active,
                "transient miss stays Active"
            );
        }
        assert_eq!(
            p.observe(true, true),
            PaceMode::Active,
            "active frame clears inactive streak"
        );

        // 4. Sustained OtherScreen enters Resting at REST_AFTER_FRAMES and wakes immediately on
        //    any target/overlay frame.
        for i in 1..REST_AFTER_FRAMES {
            assert_eq!(
                p.observe(false, true),
                PaceMode::Active,
                "inactive frame #{i} below threshold stays Active"
            );
        }
        assert_eq!(
            p.observe(false, true),
            PaceMode::Resting,
            "frame #{REST_AFTER_FRAMES} enters Resting"
        );
        assert_eq!(
            p.observe(false, true),
            PaceMode::Resting,
            "subsequent OtherScreen frames stay Resting"
        );
        assert_eq!(
            p.observe(true, true),
            PaceMode::Active,
            "recognizing a target screen wakes immediately from Resting"
        );
    }

    #[test]
    fn adaptive_pace_throttles_background_window_and_wakes_on_foreground() {
        use super::{AdaptivePace, PaceMode};

        let mut p = AdaptivePace::default();
        assert_eq!(
            p.set_in_front(false),
            (PaceMode::Resting, false),
            "background window immediately enters Resting"
        );
        assert_eq!(
            p.observe(true, true),
            PaceMode::Resting,
            "active frames while in background remain Resting"
        );
        assert_eq!(
            p.set_in_front(true),
            (PaceMode::Active, true),
            "returning to foreground immediately wakes to Active"
        );
        assert_eq!(
            p.set_in_front(true),
            (PaceMode::Active, false),
            "redundant foreground notification does not re-trigger wake"
        );
        assert_eq!(
            p.force_rest(),
            PaceMode::Resting,
            "force_rest rests immediately"
        );
        assert_eq!(
            p.wake(),
            PaceMode::Active,
            "wake resumes Active immediately"
        );
    }

    /// `TargetFastPath` uses single-sync `DirectFull` only on consecutive target frames and
    /// immediately falls back to `ProbeTopStrip` when leaving a target screen or on resync.
    #[test]
    fn target_fast_path_switches_between_direct_full_and_probe_top_strip() {
        use super::{GpuReadStrategy, TargetFastPath};

        let mut fast = TargetFastPath::default();
        assert_eq!(fast.strategy(), GpuReadStrategy::ProbeTopStrip);
        fast.record(true);
        assert_eq!(fast.strategy(), GpuReadStrategy::DirectFull);
        fast.record(true);
        assert_eq!(fast.strategy(), GpuReadStrategy::DirectFull);
        fast.record(false);
        assert_eq!(
            fast.strategy(),
            GpuReadStrategy::ProbeTopStrip,
            "single non-target frame drops back to top-strip probe"
        );
        fast.record(true);
        assert_eq!(fast.strategy(), GpuReadStrategy::DirectFull);
        fast.reset();
        assert_eq!(
            fast.strategy(),
            GpuReadStrategy::ProbeTopStrip,
            "resync resets fast path to top-strip probe"
        );
    }

    /// The credits are read every half a second, however fast the frames come.
    #[test]
    fn the_credits_are_read_by_the_clock() {
        let start = std::time::Instant::now();
        let mut last = None;
        let read: Vec<u64> = [0, 33, 200, 499, 500, 650, 1000, 1001]
            .into_iter()
            .filter(|&ms| {
                super::credits_due(&mut last, start + std::time::Duration::from_millis(ms))
            })
            .collect();
        assert_eq!(read, [0, 500, 1000], "credits sampled every 500 ms");
    }

    /// `GpuSync` must only increment `still_streak` when the reader slot is empty so `CONFIRM`
    /// repeats are never lost while an earlier `GpuChanged` or `GpuStillRepeat` is still queued.
    #[test]
    fn gpu_sync_does_not_waste_still_streak_when_slot_is_occupied() {
        use super::{CONFIRM, GpuQueueAction, GpuSync};

        let mut sync = GpuSync::default();
        assert_eq!(
            sync.next_action(true, Some((1920, 1080)), true),
            GpuQueueAction::Changed {
                width: 1920,
                height: 1080,
            },
            "changed frame emits Changed"
        );
        // Reader has not consumed the changed frame yet: unchanged frames must not advance streak.
        for _ in 0..5 {
            assert_eq!(
                sync.next_action(false, Some((1920, 1080)), false),
                GpuQueueAction::Skip,
                "occupied slot skips without advancing still_streak"
            );
        }
        // Once the reader drains each item, all CONFIRM repeats must still be emitted.
        for i in 0..CONFIRM {
            assert_eq!(
                sync.next_action(false, Some((1920, 1080)), true),
                GpuQueueAction::StillRepeat,
                "repeat #{i} emitted when slot is empty"
            );
            // Extra unchanged frames while this repeat is still in the slot must be skipped.
            assert_eq!(
                sync.next_action(false, Some((1920, 1080)), false),
                GpuQueueAction::Skip,
                "occupied slot during repeat #{i} does not burn streak"
            );
        }
        assert_eq!(
            sync.next_action(false, Some((1920, 1080)), true),
            GpuQueueAction::Skip,
            "once CONFIRM repeats have been accepted, further unchanged frames skip"
        );
    }

    /// After pause/resync, the first valid frame forces a fresh `Changed` readback even if GPU
    /// diff reports `Unchanged`, whether capture was settled or mid-streak.
    #[test]
    fn gpu_sync_resync_forces_changed_on_first_static_frame_after_pause() {
        use super::{CONFIRM, GpuQueueAction, GpuSync};

        let mut sync = GpuSync::default();
        let _ = sync.next_action(true, Some((1920, 1080)), true);
        for _ in 0..CONFIRM {
            assert_eq!(
                sync.next_action(false, Some((1920, 1080)), true),
                GpuQueueAction::StillRepeat,
                "settles CONFIRM repeats"
            );
        }
        assert_eq!(
            sync.next_action(false, Some((1920, 1080)), true),
            GpuQueueAction::Skip,
            "static screen is settled before pause"
        );

        // Pause -> resume: resync stays armed while dimensions are unavailable (e.g. minimized).
        sync.mark_resync();
        assert_eq!(
            sync.next_action(false, None, true),
            GpuQueueAction::Skip,
            "missing dimensions do not clear resync"
        );
        assert_eq!(
            sync.next_action(false, Some((1920, 1080)), true),
            GpuQueueAction::Changed {
                width: 1920,
                height: 1080,
            },
            "first valid unchanged frame after pause forces Changed reload"
        );

        // Mid-streak pause: next unchanged frame after resume must force Changed, not StillRepeat.
        assert_eq!(
            sync.next_action(false, Some((1920, 1080)), true),
            GpuQueueAction::StillRepeat,
            "one repeat queued before mid-streak pause"
        );
        sync.mark_resync();
        assert_eq!(
            sync.next_action(false, Some((1920, 1080)), true),
            GpuQueueAction::Changed {
                width: 1920,
                height: 1080,
            },
            "mid-streak pause forces Changed instead of replaying stale reading"
        );
    }

    /// End-to-end `Latest` check on Windows: `notify_gpu_incoming` queues incoming frames,
    /// tracks drops when unconsumed, `paused` stops intake and forces rest, and resume wakes
    /// capture while handing a `resync` flag to the reader.
    #[cfg(windows)]
    #[test]
    fn latest_gpu_handoff_tracks_drops_pause_and_resync() {
        use std::sync::atomic::Ordering;

        use super::{Latest, WorkItem};

        let latest = Latest::default();
        assert_eq!(
            latest.target_interval_us(),
            super::PaceMode::Active.interval_us(),
            "Latest starts with active <= 30 fps interval"
        );
        assert!(!latest.window_intake_blocked(), "unpaused intake is open");

        // Background transition drops atomic interval to RESTING; foreground recovery wakes.
        let wake_before = latest.pace_wake_gen();
        latest.note_window_front(false);
        assert_eq!(
            latest.target_interval_us(),
            super::PaceMode::Resting.interval_us(),
            "background window updates shared atomic interval to RESTING"
        );
        latest.note_window_front(true);
        assert_eq!(
            latest.target_interval_us(),
            super::PaceMode::Active.interval_us(),
            "foreground recovery restores active interval"
        );
        assert!(
            latest.pace_wake_gen() > wake_before,
            "foreground recovery bumps pace_wake_gen for immediate WGC capture"
        );

        assert!(latest.notify_gpu_incoming(), "first incoming frame queued");
        assert!(
            latest.notify_gpu_incoming(),
            "second incoming overwrites unconsumed slot"
        );
        assert_eq!(
            latest.dropped.load(Ordering::Relaxed),
            1,
            "overwriting unconsumed GpuIncoming increments dropped"
        );
        assert!(matches!(
            latest.take(),
            (WorkItem::GpuIncoming, false, false)
        ));

        // Pause drops intake lock-free; resume wakes immediately and flags resync.
        let wake_pre_pause = latest.pace_wake_gen();
        latest.set_paused(true);
        assert!(
            latest.window_intake_blocked(),
            "paused blocks WGC callback before Win32/GPU work"
        );
        assert_eq!(
            latest.target_interval_us(),
            super::PaceMode::Resting.interval_us(),
            "paused sets atomic interval to RESTING"
        );
        assert!(
            !latest.notify_gpu_incoming(),
            "notify_gpu_incoming ignores frames while paused"
        );
        latest.set_paused(false);
        assert!(
            !latest.window_intake_blocked(),
            "resume unblocks WGC intake"
        );
        assert_eq!(
            latest.target_interval_us(),
            super::PaceMode::Active.interval_us(),
            "resume restores active interval"
        );
        assert!(
            latest.pace_wake_gen() > wake_pre_pause,
            "resume bumps pace_wake_gen"
        );
        assert!(
            latest.notify_gpu_incoming(),
            "incoming frame accepted after resume"
        );
        assert!(
            matches!(latest.take(), (WorkItem::GpuIncoming, true, true)),
            "first take after resume carries resync = true and overlay_resync = true"
        );
    }

    /// End-to-end Windows GPU reader test: verifies consumer-side GPU diff, `CONFIRM` repeat
    /// convergence, single-sync `DirectFull` fast path on consecutive target frames, immediate
    /// fallback to `ProbeTopStrip` on non-target screens, and pause/resume resync.
    #[cfg(windows)]
    #[test]
    fn gpu_incoming_fast_path_confirm_resync_and_fallback_end_to_end() {
        use std::{
            path::Path,
            sync::{
                Arc, Mutex,
                atomic::{AtomicU32, Ordering},
            },
        };

        use super::{Board, CONFIRM, GpuReadStrategy, Read, Seen, gpu::CapturePipeline};
        use crate::{Recognizer, keep::Kept, live::LiveState};

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let recognizer = Recognizer::load(&root.join("data")).expect("data loads");
        let items_img = image::open(root.join("tests/fixtures/items-16x9-list-top.png"))
            .expect("items fixture opens")
            .to_rgb8();
        let mut items_changed = items_img.clone();
        items_changed.get_pixel_mut(0, items_changed.height() - 1).0[0] ^= 1;
        let home_img = image::open(root.join("tests/fixtures/other/home.png"))
            .expect("home fixture opens")
            .to_rgb8();

        let pipe = CapturePipeline::standalone().expect("D3D11 pipeline initializes");
        let tex_items = pipe.upload_rgb(&items_img).expect("upload items");
        let tex_items_2 = pipe.upload_rgb(&items_changed).expect("upload items 2");
        let tex_home = pipe.upload_rgb(&home_img).expect("upload home");
        let gpu_slot = Arc::new(Mutex::new(Some(pipe)));
        let live = LiveState::new();
        let board = Board {
            seen: Mutex::new((Seen::default(), None)),
            live: live.clone(),
            report: Box::new(|_, _| {}),
        };
        let frames = AtomicU32::new(0);
        let mut read = Read::seeded(Kept::default());

        let step = |read: &mut Read,
                    tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
                    dims: (u32, u32),
                    resync: bool| {
            gpu_slot
                .lock()
                .expect("gpu lock")
                .as_mut()
                .expect("pipe exists")
                .copy_incoming(tex, (0, 0, dims.0, dims.1))
                .expect("copy_incoming succeeds");
            read.gpu_incoming(&recognizer, &board, &frames, &gpu_slot, resync)
        };

        // Frame 1: cold ProbeTopStrip discovers Items and arms DirectFull fast path.
        assert_eq!(read.fast_path.strategy(), GpuReadStrategy::ProbeTopStrip);
        assert_eq!(
            step(&mut read, &tex_items, items_img.dimensions(), false),
            Some((true, true)),
            "first target frame is active and changed"
        );
        assert_eq!(read.fast_path.strategy(), GpuReadStrategy::DirectFull);
        assert_eq!(live.snapshot().window.changed_frame_count, 1);

        // Identical frames settle CONFIRM repeats, then skip while reporting active + unchanged.
        for _ in 0..CONFIRM {
            assert_eq!(
                step(&mut read, &tex_items, items_img.dimensions(), false),
                Some((true, false)),
                "repeat frame settles CONFIRM as active and unchanged"
            );
        }
        assert_eq!(live.snapshot().window.changed_frame_count, 1);
        let frames_settled = frames.load(Ordering::Relaxed);
        assert_eq!(
            step(&mut read, &tex_items, items_img.dimensions(), false),
            Some((true, false)),
            "settled static frame skips as active and unchanged"
        );
        assert_eq!(frames.load(Ordering::Relaxed), frames_settled);

        // Consecutive changed target frame uses DirectFull fast path and stays DirectFull.
        assert_eq!(
            step(&mut read, &tex_items_2, items_changed.dimensions(), false),
            Some((true, true)),
            "changed target frame reports active and changed"
        );
        assert_eq!(read.fast_path.strategy(), GpuReadStrategy::DirectFull);
        assert_eq!(live.snapshot().window.changed_frame_count, 2);

        // Pause/resume resync forces reload on an unchanged texture and re-arms DirectFull.
        let before_resync = frames.load(Ordering::Relaxed);
        assert_eq!(
            step(&mut read, &tex_items_2, items_changed.dimensions(), true),
            Some((true, false)),
            "resync reload on identical texture reports active with frame_changed = false"
        );
        assert_eq!(frames.load(Ordering::Relaxed), before_resync + 1);
        assert_eq!(read.fast_path.strategy(), GpuReadStrategy::DirectFull);

        // Switching to Home screen from DirectFull immediately drops back to ProbeTopStrip.
        assert_eq!(
            step(&mut read, &tex_home, home_img.dimensions(), false),
            Some((false, true)),
            "transition to Home screen reports inactive and changed"
        );
        assert_eq!(read.fast_path.strategy(), GpuReadStrategy::ProbeTopStrip);
    }

    /// CPU frames (Android / RTMP / fallback) are shared by `Arc` without cloning per frame;
    /// a pixel copy happens only when `latest_frame` is explicitly requested.
    #[test]
    fn cpu_frames_are_shared_without_cloning_until_latest_frame_is_requested() {
        use std::sync::Arc;

        fn unwrap_cpu(item: super::WorkItem) -> Arc<image::RgbImage> {
            match item {
                super::WorkItem::Cpu(img) => img,
                #[cfg(windows)]
                super::WorkItem::GpuIncoming => panic!("expected CPU work item"),
            }
        }

        let latest = super::Latest::default();
        let frame =
            image::RgbImage::from_fn(4, 3, |x, y| [(x * 10) as u8, (y * 20) as u8, 99].into());
        let expected = frame.clone();
        latest.put(frame);
        let queued = unwrap_cpu(latest.take().0);
        let cached = latest
            .last_cpu
            .lock()
            .expect("last_cpu lock")
            .clone()
            .expect("last_cpu stores the frame");
        assert!(
            Arc::ptr_eq(&queued, &cached),
            "queued CPU frame and last_cpu share the same Arc allocation"
        );
        assert_eq!(
            latest.latest_frame().as_ref(),
            Some(&expected),
            "latest_frame returns an identical RgbImage on demand"
        );
    }

    #[test]
    fn latest_reports_availability_and_reads_on_demand() {
        use std::sync::Arc;

        use crate::live::FrameSource;

        let latest = Arc::new(super::Latest::default());
        let source: Arc<dyn FrameSource> = latest.clone();
        assert!(!source.has_frame(), "no frame before put");
        assert_eq!(
            source.capture_game().expect("empty capture succeeds"),
            None,
            "capture_game returns None when empty"
        );

        let frame = image::RgbImage::from_pixel(8, 6, image::Rgb([12, 34, 56]));
        latest.put(frame.clone());
        assert!(source.has_frame(), "has_frame becomes true after put");
        assert_eq!(
            source.capture_game().expect("capture succeeds").as_ref(),
            Some(&frame),
            "capture_game returns the stored frame"
        );

        latest.set_paused(true);
        assert!(!source.has_frame(), "pausing clears retained CPU frame");
    }

    /// Regression test: pausing and resuming (or recovering after window loss) on the exact same
    /// `スケジュールを選択` screen sets `overlay_resync = true` on `Latest::take()` so `Read`
    /// clears its overlay dedup cache and re-emits `Update::ScheduleChosen` instead of leaving
    /// the overlay permanently hidden.
    #[test]
    fn overlay_resync_reemits_identical_schedule_chosen_after_pause_or_window_loss() {
        use std::sync::{Arc, Mutex};

        use crate::{keep::Kept, live::LiveState, schedule::ScheduleChosenSeen};

        let latest = super::Latest::default();
        let frame = image::RgbImage::from_pixel(4, 3, image::Rgb([1, 2, 3]));

        // Normal CPU frame delivery must NOT set overlay_resync.
        latest.put(frame.clone());
        let (_, resync, overlay_resync) = latest.take();
        assert!(resync, "CPU frames carry GPU resync");
        assert!(
            !overlay_resync,
            "normal CPU frames must not force overlay dedup reset"
        );

        // Pause -> resume sets overlay_resync on the first resumed frame.
        latest.set_paused(true);
        latest.set_paused(false);
        latest.put(frame.clone());
        let (_, _, overlay_resync) = latest.take();
        assert!(overlay_resync, "pause/resume sets overlay_resync");

        // mark_resync (called by clear_gpu / source disconnect) also sets overlay_resync.
        latest.mark_resync();
        latest.put(frame);
        let (_, _, overlay_resync) = latest.take();
        assert!(overlay_resync, "mark_resync sets overlay_resync");

        // Verify Read::clear_overlay_dedup causes observe_schedule_chosen to re-emit the same value.
        let emitted: Arc<Mutex<Vec<Option<ScheduleChosenSeen>>>> = Arc::default();
        let sink = Arc::clone(&emitted);
        let board = super::Board {
            seen: Mutex::new((super::Seen::default(), None)),
            live: LiveState::new(),
            report: Box::new(move |_status, update| {
                if let Some(super::Update::ScheduleChosen(seen)) = update {
                    sink.lock().unwrap().push(seen);
                }
            }),
        };
        let mut read = super::Read::seeded(Kept::default());
        let chosen = ScheduleChosenSeen {
            location_index: 3,
            location: "アビドス高等学校",
            school: Some("アビドス"),
        };

        read.observe_schedule_chosen(&board, Some(chosen.clone()));
        read.observe_schedule_chosen(&board, Some(chosen.clone()));
        assert_eq!(
            emitted.lock().unwrap().len(),
            1,
            "static frames deduplicate normally"
        );

        read.clear_overlay_dedup();
        read.observe_schedule_chosen(&board, Some(chosen.clone()));
        assert_eq!(
            emitted.lock().unwrap().as_slice(),
            &[Some(chosen.clone()), Some(chosen)],
            "after overlay_resync, identical ScheduleChosenSeen re-emits cleanly"
        );
    }

    fn make_list_reading(shown: Option<crate::Frame>) -> super::LastReading {
        super::LastReading {
            shown,
            place: None,
            shop_view: None,
            scrimmage: None,
            commission: None,
            mission: None,
            bounty: None,
            schedule: None,
            schedule_chosen: None,
            schedule_rooms: None,
        }
    }

    fn exact_cell(id: i64, qty: u32) -> crate::Cell {
        crate::Cell {
            id: Some(id),
            quantity: Some(crate::quantity::Count::Exact(qty)),
            ignored: false,
            badged: false,
        }
    }

    fn progress_sink_board() -> (
        super::Board,
        std::sync::Arc<std::sync::Mutex<Vec<Option<super::ListProgress>>>>,
    ) {
        use std::sync::{Arc, Mutex};
        let emitted: Arc<Mutex<Vec<Option<super::ListProgress>>>> = Arc::default();
        let sink = Arc::clone(&emitted);
        let board = super::Board {
            seen: Mutex::new((super::Seen::default(), None)),
            live: crate::live::LiveState::new(),
            report: Box::new(move |_status, update| {
                if let Some(super::Update::ListProgress(progress)) = update {
                    sink.lock().unwrap().push(progress);
                }
            }),
        };
        (board, emitted)
    }

    #[test]
    fn list_visit_accumulates_distinct_reads_and_updates_without_inflating_on_scroll() {
        use crate::{
            Frame as Shown, List, Recognizer, keep::Kept, quantity::Count, tally::CONFIRM,
        };
        use std::sync::atomic::AtomicU32;

        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let ids: Vec<i64> = recognizer
            .catalog(List::Items)
            .entries()
            .iter()
            .filter(|e| e.category == "Consumable" || !(80_000..190_000).contains(&e.id))
            .take(3)
            .map(|e| e.id)
            .collect();
        let (id0, id1, id2) = (ids[0], ids[1], ids[2]);

        let mut kept = Kept::default();
        kept.items.insert(id0, Count::Exact(13));
        kept.items.insert(id1, Count::Exact(5));
        let (board, emitted) = progress_sink_board();
        let frames = AtomicU32::new(0);
        let mut read = super::Read::seeded(kept);

        let top_cells = vec![exact_cell(id0, 13), exact_cell(id1, 8)];
        for _ in 0..CONFIRM - 1 {
            read.apply_reading(
                &recognizer,
                &board,
                &frames,
                make_list_reading(Some(Shown::List(List::Items, top_cells.clone(), false))),
            );
        }
        assert_eq!(
            emitted.lock().unwrap().as_slice(),
            &[Some(super::ListProgress {
                list: List::Items,
                read: 0,
                updated: 0,
            })]
        );

        for _ in 0..2 {
            read.apply_reading(
                &recognizer,
                &board,
                &frames,
                make_list_reading(Some(Shown::List(List::Items, top_cells.clone(), false))),
            );
        }
        assert_eq!(emitted.lock().unwrap().len(), 2);
        assert_eq!(
            emitted.lock().unwrap().last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Items,
                read: 2,
                updated: 1,
            })
        );

        let scrolled = vec![exact_cell(id1, 8), exact_cell(id2, 4)];
        for cells in [scrolled, top_cells] {
            for _ in 0..CONFIRM {
                read.apply_reading(
                    &recognizer,
                    &board,
                    &frames,
                    make_list_reading(Some(Shown::List(List::Items, cells.clone(), false))),
                );
            }
        }
        assert_eq!(
            emitted.lock().unwrap().last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Items,
                read: 3,
                updated: 2,
            })
        );
    }

    #[test]
    fn list_visit_resets_when_switching_lists_or_leaving_screen() {
        use crate::{Frame as Shown, List, Recognizer, keep::Kept, tally::CONFIRM};
        use std::sync::atomic::AtomicU32;

        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let item_id = recognizer.catalog(List::Items).entries()[0].id;
        let equip_id = recognizer.catalog(List::Equipment).entries()[0].id;
        let (board, emitted) = progress_sink_board();
        let frames = AtomicU32::new(0);
        let mut read = super::Read::seeded(Kept::default());

        let item_cells = vec![exact_cell(item_id, 10)];
        for _ in 0..CONFIRM {
            read.apply_reading(
                &recognizer,
                &board,
                &frames,
                make_list_reading(Some(Shown::List(List::Items, item_cells.clone(), false))),
            );
        }
        assert_eq!(
            emitted.lock().unwrap().last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Items,
                read: 1,
                updated: 1,
            })
        );

        // Switching directly to Equipment resets to Equipment 0/0.
        read.apply_reading(
            &recognizer,
            &board,
            &frames,
            make_list_reading(Some(Shown::List(
                List::Equipment,
                vec![exact_cell(equip_id, 100)],
                false,
            ))),
        );
        assert_eq!(
            emitted.lock().unwrap().last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Equipment,
                read: 0,
                updated: 0,
            })
        );

        // Leaving to Lobby (shown: None) emits None and clears streaks so re-entry starts at 0/0.
        read.apply_reading(&recognizer, &board, &frames, make_list_reading(None));
        assert_eq!(emitted.lock().unwrap().last().copied(), Some(None));

        read.apply_reading(
            &recognizer,
            &board,
            &frames,
            make_list_reading(Some(Shown::List(List::Items, item_cells, false))),
        );
        assert_eq!(
            emitted.lock().unwrap().last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Items,
                read: 0,
                updated: 0,
            })
        );
    }

    #[test]
    fn list_visit_handles_delayed_same_visit_update_too_small_reset_and_idle_external_ticks() {
        use crate::{
            Frame as Shown, List, Recognizer,
            keep::Kept,
            live::{CaptureSource, LiveState},
            quantity::Count,
            tally::CONFIRM,
        };
        use std::sync::atomic::AtomicU32;

        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let item_id = recognizer.catalog(List::Items).entries()[0].id;
        let mut kept = Kept::default();
        kept.items.insert(item_id, Count::Exact(10));
        let (board, emitted) = progress_sink_board();
        let frames = AtomicU32::new(0);
        let mut read = super::Read::seeded(kept);

        // First confirmed as unchanged (read: 1, updated: 0), then updated in the same visit (1, 1).
        for qty in [10, 9] {
            for _ in 0..CONFIRM {
                read.apply_reading(
                    &recognizer,
                    &board,
                    &frames,
                    make_list_reading(Some(Shown::List(
                        List::Items,
                        vec![exact_cell(item_id, qty)],
                        false,
                    ))),
                );
            }
        }
        let history = emitted.lock().unwrap().clone();
        assert!(history.contains(&Some(super::ListProgress {
            list: List::Items,
            read: 1,
            updated: 0,
        })));
        assert_eq!(
            history.last().copied().flatten(),
            Some(super::ListProgress {
                list: List::Items,
                read: 1,
                updated: 1,
            })
        );

        // A frame below 1280 px (`too_small`) resets active ListVisit to None immediately.
        let tiny = image::RgbImage::new(1024, 768);
        read.frame(&recognizer, &board, &frames, &tiny);
        assert_eq!(emitted.lock().unwrap().last().copied(), Some(None));

        // Idle external Searching / Waiting ticks (`false -> false`) must NOT arm overlay_resync.
        let latest = super::Latest::default();
        let live = LiveState::new();
        super::on_external_stream(&latest, &live, CaptureSource::Phone, &latest.phone, false);
        latest.put(image::RgbImage::new(4, 3));
        assert!(
            !latest.take().2,
            "non-streaming Phone tick must not arm overlay_resync"
        );
        // Actual disconnect (`true -> false`) DOES arm overlay_resync.
        super::on_external_stream(&latest, &live, CaptureSource::Phone, &latest.phone, true);
        super::on_external_stream(&latest, &live, CaptureSource::Phone, &latest.phone, false);
        latest.put(image::RgbImage::new(4, 3));
        assert!(
            latest.take().2,
            "disconnecting an active Phone stream must arm overlay_resync"
        );
    }

    #[test]
    fn handle_resync_clears_unfinished_student_and_shop_streaks() {
        use crate::{
            Frame as Shown, Recognizer,
            keep::Kept,
            shop::{Offer, Seen as ShopSeen},
            student::Training,
            tally::CONFIRM,
        };
        use std::sync::atomic::AtomicU32;

        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let (board, _) = progress_sink_board();
        let frames = AtomicU32::new(0);
        let mut read = super::Read::seeded(Kept::default());

        let training = Training {
            level: Some(90),
            rarity: Some(5),
            bond: Some(34),
            skills: [Some(5), Some(10), Some(10), Some(10)],
            weapon: Some(None),
            equipment: [None; 3],
            gear: Some(0),
            ability: [Some(0); 3],
        };
        for _ in 0..CONFIRM - 1 {
            read.apply_reading(
                &recognizer,
                &board,
                &frames,
                make_list_reading(Some(Shown::Student(Some(10005), training))),
            );
        }
        read.handle_resync(&board);
        read.apply_reading(
            &recognizer,
            &board,
            &frames,
            make_list_reading(Some(Shown::Student(Some(10005), training))),
        );
        assert!(
            read.roster.students().is_empty(),
            "resync must reset unfinished student confirmation streaks"
        );

        let shop_seen = ShopSeen {
            shop: "総力戦",
            offers: vec![Offer {
                id: 1,
                coin: 0,
                left: 3,
                price: None,
            }],
            held: vec![Some(530)],
            cards: Vec::new(),
        };
        for _ in 0..CONFIRM - 1 {
            read.apply_reading(
                &recognizer,
                &board,
                &frames,
                make_list_reading(Some(Shown::Shop(shop_seen.clone()))),
            );
        }
        read.handle_resync(&board);
        read.apply_reading(
            &recognizer,
            &board,
            &frames,
            make_list_reading(Some(Shown::Shop(shop_seen))),
        );
        assert!(
            !read.shelves.shelves().contains_key("総力戦"),
            "resync must reset unfinished shop coin and offer streaks"
        );
    }

    #[test]
    fn arena_shop_frame_emits_place_and_shop_view_without_recording_shelves() {
        use super::{Board, Seen, Update};
        use crate::{Recognizer, keep::Kept, live::LiveState, shop::ARENA_SCREEN, tally::CONFIRM};
        use std::sync::{Arc, Mutex, atomic::AtomicU32};

        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/titles/shop-senjutsu.png");
        let shot = image::open(&fixture)
            .expect("senjutsu fixture loads")
            .to_rgb8();
        let updates: Arc<Mutex<Vec<Update>>> = Arc::default();
        let sink = Arc::clone(&updates);
        let board = Board {
            seen: Mutex::new((Seen::default(), None)),
            live: LiveState::new(),
            report: Box::new(move |_status, update| {
                if let Some(update) = update {
                    sink.lock().unwrap().push(update);
                }
            }),
        };
        let frames = AtomicU32::new(0);
        let mut read = super::Read::seeded(Kept::default());

        for _ in 0..CONFIRM {
            let (reads, place) = read.frame(&recognizer, &board, &frames, &shot);
            assert!(
                !reads,
                "overlay-only arena shop is not a shelf-recording target"
            );
            assert_eq!(place, Some(Place::Screen(ARENA_SCREEN)));
        }
        assert!(
            read.shelves.shelves().is_empty(),
            "戦術対抗戦 must never write to Shelves"
        );
        let emitted = updates.lock().unwrap().clone();
        assert!(
            !emitted.iter().any(|u| matches!(u, Update::Shops(_))),
            "戦術対抗戦 must never emit Update::Shops"
        );
        assert!(
            emitted
                .iter()
                .any(|u| matches!(u, Update::Place(Some(Place::Screen(s))) if *s == ARENA_SCREEN)),
            "戦術対抗戦 settles Place::Screen(ARENA_SCREEN)"
        );
        let shop_view = emitted
            .iter()
            .find_map(|u| match u {
                Update::ShopView(v) => Some(v),
                _ => None,
            })
            .expect("戦術対抗戦 emits Update::ShopView");
        assert_eq!(shop_view.shop, ARENA_SCREEN);
        assert_eq!(
            shop_view.cards.iter().filter(|c| c.eleph).count(),
            2,
            "戦術対抗戦 fixture has 2 student eleph cards"
        );
    }
}
