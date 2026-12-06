//! Watches Blue Archive: captures its window while it runs and reads the item
//! list from the newest frame, dropping frames the reader could not keep up with.
//! The game runs on Windows only; elsewhere there is nothing to capture yet,
//! and what carries the frames lies unused.
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
mod window;

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use image::RgbImage;
use serde::Serialize;

use crate::{
    Frame as Shown, List, Recognizer, Row,
    android::{Link, Phone},
    broadcast::{Cast, Receiver},
    keep::{Kept, now},
    ledger::{self, Ledger},
    live::{
        CaptureBackend, CaptureSource, FrameMeta, FrameSource, LiveState, RecognitionDiagnostics,
    },
    quantity::Count,
    schedule, screen,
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

/// What changed in a tally, in the link to a phone, or in waiting for a
/// streaming app.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    List(List, Vec<Row>),
    Students(Vec<StudentRow>),
    Credits(u64),
    Shops(Vec<ShopRow>),
    /// Where the game is now, or nowhere the window follows.
    Place(Option<Place>),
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

/// Capture cadence while reading target screens: ~60 fps (16 ms).
pub(crate) const READING: Duration = Duration::from_millis(16);
/// Capture cadence while resting on non-target screens or paused: 20 fps (50 ms).
/// Unchanged frames on Windows skip on the GPU in < 0.2 ms without waking the reader.
pub(crate) const RESTING: Duration = Duration::from_millis(50);

/// When the next frame is due: frames come faster than they are worth reading.
#[derive(Debug, Default)]
struct Pace {
    /// When the last frame was taken.
    last: Option<Instant>,
    /// Whether the last frame read showed nothing read (or the reading is paused).
    resting: bool,
}

impl Pace {
    /// Whether a frame come at `now` is taken: one far enough after the last taken.
    fn due(&mut self, now: Instant) -> bool {
        let apart = if self.resting { RESTING } else { READING };
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < apart)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// Work queued for the reader thread.
enum WorkItem {
    /// A CPU-resident frame (Android ADB, RTMP stream, or Windows CPU fallback).
    Cpu(Arc<RgbImage>),
    /// A changed Windows GPU-resident frame (reader pulls only the needed ROIs).
    #[cfg(windows)]
    GpuChanged { width: u32, height: u32 },
    /// An unchanged Windows GPU frame within the `CONFIRM` streak (replays cached reading).
    #[cfg(windows)]
    GpuStillRepeat,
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

/// Reader queue slot paired with GPU repeat/resync state under one mutex so capture, pause,
/// and reader transitions cannot race on `still_streak` or `need_resync`.
#[derive(Default)]
struct Slot {
    item: Option<WorkItem>,
    sync: GpuSync,
}

/// The newest frame, replaced by every new one until the reader takes it.
#[derive(Default)]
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
    pace: Mutex<Pace>,
}

impl Latest {
    /// Whether reading is currently paused.
    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Pauses or resumes reading, ensuring resume forces a fresh GPU readback even on a
    /// static screen.
    fn set_paused(&self, paused: bool) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if paused {
            self.paused.store(true, Ordering::Release);
            slot.item = None;
            slot.sync.mark_resync();
            *self.last_cpu.lock().unwrap_or_else(PoisonError::into_inner) = None;
        } else {
            if self.paused.load(Ordering::Acquire) {
                slot.sync.mark_resync();
            }
            self.paused.store(false, Ordering::Release);
        }
        drop(slot);
        if paused {
            self.rest(true);
        } else {
            let mut pace = self.pace.lock().unwrap_or_else(PoisonError::into_inner);
            pace.last = None;
            pace.resting = false;
        }
    }

    /// Forces the next valid GPU frame to reload from GPU even if unchanged, and drops any
    /// queued `GpuStillRepeat` that could otherwise replay a stale reading.
    fn mark_resync(&self) {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        slot.sync.mark_resync();
        #[cfg(windows)]
        if matches!(slot.item, Some(WorkItem::GpuStillRepeat)) {
            slot.item = None;
        }
    }

    /// Whether a frame come now is taken (see `Pace`): asked before the work of making it.
    fn due(&self) -> bool {
        self.pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .due(Instant::now())
    }

    /// Whether a frame of the game's window come now is taken: none while paused or while a
    /// phone's screen comes in.
    fn window_due(&self) -> bool {
        !self.is_paused()
            && !self.phone.load(Ordering::Relaxed)
            && !self.cast.load(Ordering::Relaxed)
            && self.due()
    }

    /// Frames are taken slower from now (`resting`), or as fast as they are read.
    fn rest(&self, resting: bool) {
        self.pace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resting = resting;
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

    /// Submits an ingested GPU frame to the reader slot, advancing `still_streak` only when
    /// a repeat is actually queued and forcing a full reload after pause/resync.
    #[cfg(windows)]
    fn submit_gpu(&self, ingest: gpu::Ingest, dims: Option<(u32, u32)>) -> bool {
        if self.is_paused()
            || self.phone.load(Ordering::Relaxed)
            || self.cast.load(Ordering::Relaxed)
        {
            return false;
        }
        let (changed, dims) = match ingest {
            gpu::Ingest::Changed { width, height } => (true, Some((width, height))),
            gpu::Ingest::Unchanged => (false, dims),
        };
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_paused()
            || self.phone.load(Ordering::Relaxed)
            || self.cast.load(Ordering::Relaxed)
        {
            return false;
        }
        let slot_empty = slot.item.is_none();
        match slot.sync.next_action(changed, dims, slot_empty) {
            GpuQueueAction::Skip => false,
            GpuQueueAction::Changed { width, height } => {
                if slot
                    .item
                    .replace(WorkItem::GpuChanged { width, height })
                    .is_some()
                {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
                self.ready.notify_one();
                true
            }
            GpuQueueAction::StillRepeat => {
                slot.item = Some(WorkItem::GpuStillRepeat);
                self.ready.notify_one();
                true
            }
        }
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
        slot.sync.mark_resync();
        if slot.item.replace(WorkItem::Cpu(shared)).is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.ready.notify_one();
    }

    fn take(&self) -> WorkItem {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(frame) = slot.item.take() {
                return frame;
            }
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Returns whether a captured frame is currently available without triggering GPU readback.
    fn has_frame(&self) -> bool {
        let external = self.phone.load(Ordering::Relaxed) || self.cast.load(Ordering::Relaxed);
        #[cfg(windows)]
        if !external {
            let guard = self.gpu.lock().unwrap_or_else(PoisonError::into_inner);
            if guard
                .as_ref()
                .is_some_and(|pipe| pipe.dimensions().is_some())
            {
                return true;
            }
        }
        let _ = external;
        self.last_cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// On-demand CPU readback of the latest captured frame (native client resolution),
    /// propagating GPU readback errors to callers such as MCP tools.
    fn try_latest_frame(&self) -> Result<Option<RgbImage>, String> {
        let external = self.phone.load(Ordering::Relaxed) || self.cast.load(Ordering::Relaxed);
        #[cfg(windows)]
        if !external {
            let mut guard = self.gpu.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pipe) = guard.as_mut()
                && let Some(image) = pipe.readback_full()?
            {
                return Ok(Some(image));
            }
        }
        let _ = external;
        Ok(self
            .last_cpu
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            .cloned())
    }

    /// On-demand CPU readback of the latest captured frame (native client resolution).
    fn latest_frame(&self) -> Option<RgbImage> {
        self.try_latest_frame().ok().flatten()
    }
}

struct LatestFrames(Arc<Latest>);

impl FrameSource for LatestFrames {
    fn capture_game(&self) -> Result<Option<RgbImage>, String> {
        self.0.try_latest_frame()
    }

    fn has_frame(&self) -> bool {
        self.0.has_frame()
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
        live: live.clone(),
        report: Box::new(report),
    });
    let latest = Arc::new(Latest::default());
    live.set_frame_source(Some(Arc::new(LatestFrames(Arc::clone(&latest)))));
    let frames = Arc::new(AtomicU32::new(0));
    let phone = {
        let (latest, windowed, board) = (latest.clone(), latest.clone(), board.clone());
        let (live_frame, live_link) = (live.clone(), live.clone());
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
                windowed.phone.store(streaming, Ordering::Relaxed);
                if streaming {
                    live_link.note_source_found(CaptureSource::Phone, None, None, false);
                } else {
                    *windowed
                        .last_cpu
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = None;
                    windowed.mark_resync();
                    live_link.note_source_gone(CaptureSource::Phone);
                }
                board.update(|seen| seen.phone = streaming);
                board.changed(Update::Phone(link.clone()));
            },
        ))
    };
    let watcher = Watcher {
        board: board.clone(),
        latest: latest.clone(),
        phone: phone.clone(),
        cast: receiver(&latest, &board, &live),
    };

    // The reader: the newest frame into the tally.
    {
        let (board, latest, frames) = (board.clone(), latest.clone(), frames.clone());
        thread::spawn(move || {
            let mut read = Read::seeded(kept);
            loop {
                let item = latest.take();
                // Paused, frames are taken and dropped unread; clear cached reading so resume
                // reloads the live screen instead of replaying stale state.
                if latest.is_paused() {
                    read.clear_last_reading();
                    #[cfg(windows)]
                    read.shrink_idle_buffers(&latest.gpu);
                    latest.mark_resync();
                    latest.rest(true);
                    continue;
                }
                let reads = match item {
                    WorkItem::Cpu(shot) => read.frame(&recognizer, &board, &frames, &shot),
                    #[cfg(windows)]
                    WorkItem::GpuChanged { width, height } => {
                        read.gpu_frame(&recognizer, &board, &frames, &latest.gpu, (width, height))
                    }
                    #[cfg(windows)]
                    WorkItem::GpuStillRepeat => read.repeat_last(&recognizer, &board, &frames),
                };
                latest.rest(!reads);
            }
        });
    }

    phone.start();
    // The watcher: the game's window into a capture, and the frame rate.
    #[cfg(windows)]
    thread::spawn(move || window::look(&board, &latest, &live, &frames));
    #[cfg(not(windows))]
    board.update(|seen| seen.game = Game::NoSource);
    watcher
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
            windowed.cast.store(receiving, Ordering::Relaxed);
            if receiving {
                live_cast.note_source_found(CaptureSource::Cast, None, None, false);
            } else {
                *windowed
                    .last_cpu
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                windowed.mark_resync();
                live_cast.note_source_gone(CaptureSource::Cast);
            }
            board.update(|seen| seen.cast = receiving);
            board.changed(Update::Cast(cast.clone()));
        },
    )
}

/// Consecutive non-target frames before shrinking full-frame readback buffers back to strip size.
#[cfg(windows)]
const IDLE_SHRINK_FRAMES: u32 = 20;

/// What the reader has read so far.
struct Read {
    tallies: HashMap<List, Tally>,
    roster: Roster,
    credits: Credits,
    /// When the credits were last read.
    credits_at: Option<Instant>,
    shelves: Shelves,
    place: Steady<Option<Place>>,
    /// What tells a training or a purchase from one the lists may show already.
    ledger: Ledger,
    /// Last reading result kept for zero-readback `GpuStillRepeat` frames settling `CONFIRM`.
    last_reading: Option<(Option<Shown>, Option<Place>)>,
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
            roster: Roster::seeded(kept.students),
            credits: Credits(Steady::new(kept.credits)),
            credits_at: None,
            place: Steady::new(None),
            shelves: Shelves::seeded(kept.shops),
            last_reading: None,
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
    /// what changed; `frames` counts the frames read. Whether it showed
    /// something read.
    fn frame(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        shot: &RgbImage,
    ) -> bool {
        if screen::too_small(shot) {
            self.last_reading = None;
            board.live.record_reading(
                None,
                None,
                RecognitionDiagnostics {
                    last_read_kind: "too_small",
                    ..Default::default()
                },
            );
            board.update(|seen| seen.sight = Sight::TooSmall);
            return false;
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
    ) -> bool {
        let read = recognizer.read_frame(shot);
        if credits_due(&mut self.credits_at, Instant::now())
            && let Some(changed) = self.credits.observe(recognizer.read_credits(shot))
        {
            board.changed(Update::Credits(changed));
        }
        let place = match &read {
            Some(Shown::Shop(seen)) => Some(Place::Shop(seen.shop)),
            Some(_) => None,
            None => place_of(recognizer, shot),
        };
        self.apply_reading(recognizer, board, frames, read, place)
    }

    /// Clears any cached reading so subsequent `GpuStillRepeat` frames cannot replay stale data.
    fn clear_last_reading(&mut self) {
        self.last_reading = None;
    }

    /// Processes a Windows GPU-resident frame by reading back only the small top-bar ROI first
    /// and avoiding full-frame readback on non-target screens.
    #[cfg(windows)]
    fn gpu_frame(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        (width, height): (u32, u32),
    ) -> bool {
        self.last_reading = None;
        // Window client areas <= 16:9 have safe_area (0, width); reject too-small without GPU read.
        if width > height
            && u64::from(width) * 9 <= u64::from(height) * 16
            && screen::unit(width, height) * 16.0 / 9.0 < 1500.0
        {
            self.last_reading = None;
            board.live.record_reading(
                None,
                None,
                RecognitionDiagnostics {
                    last_read_kind: "too_small",
                    ..Default::default()
                },
            );
            board.update(|seen| seen.sight = Sight::TooSmall);
            return false;
        }
        let (norm_w, norm_h, mode) = gpu::normalize_plan(width, height);
        let norm_u = screen::unit(norm_w, norm_h);
        let strip_h = ((0.09 * norm_u).ceil() as u32).clamp(64, norm_h);
        let src_strip_h =
            ((strip_h as f32 * height as f32 / norm_h as f32).ceil() as u32).clamp(1, height);

        // Read ONLY the small top-bar strip (~4% of frame) and 4-byte shop menu probe.
        let mut strip_buf = std::mem::take(&mut self.strip_buf);
        let probe = {
            let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(pipe) = guard.as_mut() else {
                self.strip_buf = strip_buf;
                return false;
            };
            if pipe.dimensions() != Some((width, height)) {
                self.strip_buf = strip_buf;
                return false;
            }
            let ok = pipe.read_roi_into(
                (0, 0, width, src_strip_h),
                (norm_w, strip_h),
                mode,
                &mut strip_buf,
            );
            let has_shop = pipe.has_shop_menu().unwrap_or(false);
            (ok.is_ok(), has_shop)
        };
        if !probe.0 {
            self.strip_buf = strip_buf;
            return false;
        }
        let Some(top_strip) = RgbImage::from_raw(norm_w, strip_h, strip_buf) else {
            return false;
        };

        let is_target = probe.1 || recognizer.top_strip_is_target(&top_strip);
        if is_target {
            self.idle_frames = 0;
            self.strip_buf = top_strip.into_raw();
            return self.gpu_read_full_normalized(
                recognizer,
                board,
                frames,
                gpu_slot,
                (width, height),
                (norm_w, norm_h, mode),
            );
        }

        // Non-target screen: read credits and raw title directly from the top-bar strip.
        if credits_due(&mut self.credits_at, Instant::now())
            && let Some(changed) = self.credits.observe(recognizer.read_credits(&top_strip))
        {
            board.changed(Update::Credits(changed));
        }
        let raw_title = recognizer.read_title_raw(&top_strip);
        self.strip_buf = top_strip.into_raw();

        let place = self.gpu_non_target_place(
            recognizer,
            gpu_slot,
            raw_title,
            (width, height),
            (norm_w, norm_h, mode),
        );
        if matches!(raw_title, Some("任務" | "ショップ" | schedule::CHOSEN)) {
            self.idle_frames = 0;
        } else {
            self.idle_frames = self.idle_frames.saturating_add(1);
            if self.idle_frames == IDLE_SHRINK_FRAMES {
                self.shrink_idle_buffers(gpu_slot);
            }
        }
        self.apply_reading(recognizer, board, frames, None, place)
    }

    /// Resolves `Place` on a non-target GPU frame without full-frame readback whenever possible.
    #[cfg(windows)]
    fn gpu_non_target_place(
        &mut self,
        recognizer: &Recognizer,
        gpu_slot: &Arc<Mutex<Option<gpu::CapturePipeline>>>,
        raw_title: Option<&'static str>,
        (width, height): (u32, u32),
        (norm_w, norm_h, mode): (u32, u32, gpu::FilterMode),
    ) -> Option<Place> {
        match raw_title {
            Some("任務" | "ショップ" | schedule::CHOSEN) => {
                // Rare transition screens whose sub-place lies below the top bar.
                let mut frame_buf = std::mem::take(&mut self.frame_buf);
                let ok = {
                    let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.as_mut().is_some_and(|pipe| {
                        pipe.read_roi_into(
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
                let place = place_of(recognizer, &shot);
                self.frame_buf = shot.into_raw();
                place
            }
            Some(name) => Some(Place::Screen(name)),
            None => {
                // Read ONLY the small schedule dialog ROOM_AREA ROI (~100 KB) instead of full frame.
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
                        pipe.read_roi_into((sx, sy, sw, sh), (rw, rh), mode, &mut room_buf)
                            .is_ok()
                    })
                };
                if ok {
                    if let Some(crop) = RgbImage::from_raw(rw, rh, room_buf) {
                        let loc = recognizer
                            .read_first_room_in_crop(&crop, (norm_w, norm_h))
                            .map(|l| Place::Schedule(l.school));
                        self.room_buf = crop.into_raw();
                        loc
                    } else {
                        None
                    }
                } else {
                    self.room_buf = room_buf;
                    None
                }
            }
        }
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
    ) -> bool {
        let mut frame_buf = std::mem::take(&mut self.frame_buf);
        let ok = {
            let mut guard = gpu_slot.lock().unwrap_or_else(PoisonError::into_inner);
            guard.as_mut().is_some_and(|pipe| {
                pipe.read_roi_into(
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
            return false;
        }
        let Some(shot) = RgbImage::from_raw(norm_w, norm_h, frame_buf) else {
            return false;
        };
        let reads = self.read_normalized(recognizer, board, frames, &shot);
        self.frame_buf = shot.into_raw();
        reads
    }

    /// Replays the cached reading for an unchanged GPU frame so `CONFIRM` settles without
    /// GPU readback or recognition work.
    #[cfg(windows)]
    fn repeat_last(&mut self, recognizer: &Recognizer, board: &Board, frames: &AtomicU32) -> bool {
        let Some((read, place)) = self.last_reading.clone() else {
            return false;
        };
        self.apply_reading(recognizer, board, frames, read, place)
    }

    fn apply_reading(
        &mut self,
        recognizer: &Recognizer,
        board: &Board,
        frames: &AtomicU32,
        read: Option<Shown>,
        place: Option<Place>,
    ) -> bool {
        self.last_reading = Some((read.clone(), place));
        let reads = read.is_some();
        frames.fetch_add(1, Ordering::Relaxed);
        if let Some(place) = self.place.observe(place) {
            board.changed(Update::Place(place));
        }
        let (screen, diagnostics) = diagnostics_of(read.as_ref());
        board.live.record_reading(screen, place, diagnostics);
        board.update(|seen| {
            seen.sight = screen.map_or(Sight::Other, Sight::Screen);
        });
        self.ledger.frame();
        match read {
            Some(Shown::List(list, cells, start)) => {
                self.ledger.listed(list);
                let tally = self.tallies.entry(list).or_default();
                let gone = recognizer
                    .catalog(list)
                    .gaps(&cells, start, |id| tally.held(id));
                if tally.observe(&cells, &gone) {
                    self.tell_list(recognizer, board, list);
                }
            }
            Some(Shown::Student(Some(id), training)) => {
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
                let (changed, lists) = self.shop(recognizer, &seen, &now());
                // The item list and the shops are told below, with the coins.
                if lists.contains(&List::Equipment) {
                    self.tell_list(recognizer, board, List::Equipment);
                }
                let bought = lists.contains(&List::Items);
                let items = self.tallies.entry(List::Items).or_default();
                shop_seen(recognizer, &self.shelves, items, board, (changed, bought));
            }
            _ => {}
        }
        reads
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
            match latest.take() {
                super::WorkItem::Cpu(img) => assert_eq!(img.width(), 3, "phone frame taken"),
                #[cfg(windows)]
                _ => panic!("expected CPU frame"),
            }
            source.store(false, std::sync::atomic::Ordering::Relaxed);
            latest.put_window(image::RgbImage::new(2, 1));
            match latest.take() {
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

    /// Frames come every 10 ms: while the game shows something read, one is taken every 16 ms
    /// (~60 fps); while it shows nothing read, one every 50 ms (20 fps).
    #[test]
    fn frames_are_taken_slower_while_nothing_reads() {
        let start = std::time::Instant::now();
        let taken = |resting: bool| -> Vec<u64> {
            let mut pace = super::Pace {
                last: None,
                resting,
            };
            (0..20)
                .map(|n| n * 10)
                .filter(|&ms| pace.due(start + std::time::Duration::from_millis(ms)))
                .collect()
        };
        assert_eq!(
            taken(false),
            [0, 20, 40, 60, 80, 100, 120, 140, 160, 180],
            "60 fps cadence while reading"
        );
        assert_eq!(
            taken(true),
            [0, 50, 100, 150],
            "resting cadence while nothing reads"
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

    /// End-to-end `Latest` check on Windows: `CONFIRM` settles even when the slot is busy,
    /// `paused` stops GPU intake, and resume reloads a static screen as `GpuChanged`.
    #[cfg(windows)]
    #[test]
    fn latest_gpu_confirm_converges_despite_occupied_slot_and_resyncs_after_pause() {
        use super::{CONFIRM, Latest, WorkItem, gpu::Ingest};

        let latest = Latest::default();
        let dims = Some((1920, 1080));
        assert!(
            latest.submit_gpu(
                Ingest::Changed {
                    width: 1920,
                    height: 1080,
                },
                dims,
            ),
            "initial Changed frame is queued"
        );
        for _ in 0..5 {
            assert!(
                !latest.submit_gpu(Ingest::Unchanged, dims),
                "Unchanged frames do not overwrite unconsumed GpuChanged"
            );
        }
        assert!(
            matches!(
                latest.take(),
                WorkItem::GpuChanged {
                    width: 1920,
                    height: 1080
                }
            ),
            "reader receives the initial GpuChanged"
        );

        for i in 0..CONFIRM {
            assert!(
                latest.submit_gpu(Ingest::Unchanged, dims),
                "repeat #{i} is accepted once slot is empty"
            );
            assert!(
                !latest.submit_gpu(Ingest::Unchanged, dims),
                "duplicate repeat while slot is full is skipped"
            );
            assert!(
                matches!(latest.take(), WorkItem::GpuStillRepeat),
                "reader receives repeat #{i}"
            );
        }
        assert!(
            !latest.submit_gpu(Ingest::Unchanged, dims),
            "settled static screen skips after CONFIRM repeats"
        );

        // Pause drops intake and gates `window_due`; resume forces GpuChanged on static screen.
        latest.set_paused(true);
        assert!(!latest.window_due(), "window_due is false while paused");
        assert!(
            !latest.submit_gpu(Ingest::Unchanged, dims),
            "submit_gpu ignores frames while paused"
        );
        latest.set_paused(false);
        assert!(latest.window_due(), "window_due resumes immediately");
        assert!(
            latest.submit_gpu(Ingest::Unchanged, dims),
            "first static frame after resume is queued"
        );
        assert!(
            matches!(
                latest.take(),
                WorkItem::GpuChanged {
                    width: 1920,
                    height: 1080
                }
            ),
            "first static frame after resume forces GpuChanged reload"
        );

        // Pause while a GpuStillRepeat is pending clears it and forces reload on resume.
        assert!(
            latest.submit_gpu(Ingest::Unchanged, dims),
            "first repeat after resync is queued"
        );
        latest.set_paused(true);
        latest.set_paused(false);
        assert!(
            latest.submit_gpu(Ingest::Unchanged, dims),
            "resync after mid-streak pause queues frame"
        );
        assert!(
            matches!(
                latest.take(),
                WorkItem::GpuChanged {
                    width: 1920,
                    height: 1080
                }
            ),
            "stale pending GpuStillRepeat is cleared and replaced by GpuChanged"
        );
    }

    /// CPU frames (Android / RTMP / fallback) are shared by `Arc` without cloning per frame;
    /// a pixel copy happens only when `latest_frame` is explicitly requested.
    #[test]
    fn cpu_frames_are_shared_without_cloning_until_latest_frame_is_requested() {
        use std::sync::Arc;

        fn unwrap_cpu(item: super::WorkItem) -> Option<Arc<image::RgbImage>> {
            match item {
                super::WorkItem::Cpu(img) => Some(img),
                #[cfg(windows)]
                _ => None,
            }
        }

        let latest = super::Latest::default();
        let frame =
            image::RgbImage::from_fn(4, 3, |x, y| [(x * 10) as u8, (y * 20) as u8, 99].into());
        let expected = frame.clone();
        latest.put(frame);
        let queued = unwrap_cpu(latest.take()).expect("expected CPU work item");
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
    fn latest_frames_adapter_reports_availability_and_reads_on_demand() {
        use std::sync::Arc;

        use crate::live::FrameSource;

        let latest = Arc::new(super::Latest::default());
        let source = super::LatestFrames(Arc::clone(&latest));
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
}
