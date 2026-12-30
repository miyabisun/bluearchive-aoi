//! What the window shows and does: the snapshot the watcher keeps current, kept on disk, and the
//! window's commands (marking students, reserving cards, exporting, pausing, the phone and the
//! streaming app, the cursor, updates).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use futures::channel::mpsc::UnboundedSender;
use serde::Serialize;

use crate::{
    List, Recognizer, Row,
    android::Link,
    bounty::BountySeen,
    broadcast::Cast,
    commission::CommissionSeen,
    cursor::{Highlight, Palette},
    export,
    ground::{Behind, Ground},
    guide::{self, Mark, ScreenViews, ShopView},
    keep::{self, Kept, ReadAt, now},
    kinds::Kinds,
    live::{DataCounts, LiveState},
    mission::MissionSeen,
    overlay::{OverlayHost, OverlayState},
    plan::{BlueprintRow, NeedRow, Target, UnknownRow},
    schedule::{ScheduleChosenSeen, ScheduleRoomsSeen, ScheduleSeen},
    scrimmage::ScrimmageSeen,
    shop::ShopRow,
    strategy::{PlanShop, Reserve},
    student::Training,
    supply::ProcureLine,
    tally::Tally,
    update,
    watch::{self, ListProgress, Place, Status, StudentRow, Update},
    work::{HardCard, WorkRows},
};

/// Everything the window shows; sent whole on every change.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub status: Status,
    /// Where the game is, for the work tab to open what it shows.
    pub place: Option<Place>,
    pub items: Vec<Row>,
    pub equipment: Vec<Row>,
    pub students: Vec<StudentRow>,
    pub credits: Option<u64>,
    pub shops: Vec<ShopRow>,
    /// The students marked for training and their targets.
    pub targets: Vec<TargetRow>,
    /// What the targets take against what is held, and what could not be counted.
    pub plan: Vec<NeedRow>,
    /// The blueprints the targets take, slot by slot.
    pub blueprints: Vec<BlueprintRow>,
    pub plan_unknown: Vec<UnknownRow>,
    /// The plan's lines that fall short, with what could make each up.
    pub procure: Vec<ProcureLine>,
    /// Counts the times the plan's ground was read again (`reload_plan`): the
    /// window's payments hold until it changes.
    pub plan_version: u32,
    /// The students as the plan counts them (see `Ground`); what is held it counts as read now.
    #[serde(skip)]
    pub ground: Ground,
    /// The marked students read trained otherwise since the plan's ground, none while there
    /// is none.
    pub plan_behind: Option<Behind>,
    /// The item and equipment tabs' tables by kind.
    pub kinds: Kinds,
    /// The daily plays against what is held.
    pub work: WorkRows,
    /// The students' elephs the hard missions drop, those reserved marked.
    pub hard: Vec<HardCard>,
    /// The month-end shops' purchase plan.
    pub month_end: Vec<PlanShop>,
    /// The cards reserved in it.
    #[serde(skip)]
    pub reserved: BTreeSet<Reserve>,
    pub read_at: ReadAt,
    /// Why what was read could not be kept or brought back, while it lasts.
    pub keep_error: Option<String>,
    /// Where the link to a phone stands.
    pub phone: Link,
    /// Where waiting for a streaming app stands.
    pub cast: Cast,
}

/// A student marked for training, with the target, and the student's name
/// and training as the plan counts them from (none for a student never read).
#[derive(Debug, Clone, Serialize)]
pub struct TargetRow {
    pub id: i64,
    pub target: Target,
    pub name: String,
    pub training: Option<Training>,
}

/// Where what is read is kept: `state.json` in the app's folder, brought back
/// on the next run, and `Documents\Aoi\aoi.yaml`, the latest of it to read.
#[derive(Clone)]
pub struct Places {
    pub state: PathBuf,
    pub latest: PathBuf,
    /// Where the window's choices are kept (see `settings`).
    pub settings: PathBuf,
    /// Where an export goes: `Documents\Aoi`.
    pub exports: PathBuf,
}

impl Snapshot {
    /// The window as it starts: what was kept, before anything is read.
    pub fn starting(recognizer: &Recognizer, kept: &Kept, keep_error: Option<String>) -> Self {
        let rows = |list, counts: &std::collections::BTreeMap<i64, crate::quantity::Count>| {
            recognizer.rows(list, &Tally::seeded(counts.clone().into_iter().collect()))
        };
        let mut snapshot = Self {
            status: Status::NoGame,
            place: None,
            items: rows(List::Items, &kept.items),
            equipment: rows(List::Equipment, &kept.equipment),
            students: watch::student_rows(recognizer, &kept.students),
            credits: kept.credits,
            shops: recognizer.shop_rows(&kept.shops, &kept.items.clone().into_iter().collect()),
            targets: Vec::new(),
            plan: Vec::new(),
            blueprints: Vec::new(),
            plan_unknown: Vec::new(),
            procure: Vec::new(),
            plan_version: 0,
            ground: Ground::default(),
            plan_behind: None,
            kinds: Kinds::default(),
            work: recognizer.work_rows(&[], &[], None),
            hard: Vec::new(),
            month_end: Vec::new(),
            reserved: kept.reserved.clone(),
            read_at: kept.read_at.clone(),
            keep_error,
            phone: Link::Unpaired,
            cast: Cast::Off,
        };
        snapshot.reground();
        snapshot.retarget(&kept.targets);
        snapshot.rework(recognizer);
        snapshot
    }

    /// Takes the students as read now as the plan's ground (see `Snapshot::ground`).
    fn reground(&mut self) {
        self.ground = Ground {
            students: self.students.clone(),
            read_at: self.read_at.students.clone(),
        };
        self.plan_version += 1;
    }

    pub fn targets(&self) -> BTreeMap<i64, Target> {
        self.targets.iter().map(|t| (t.id, t.target)).collect()
    }

    /// A student as the plan counts them: as the ground has them, one read since it was taken
    /// as read now.
    fn grounded(&self, id: i64) -> Option<&StudentRow> {
        let mut students = self.ground.students.iter().chain(&self.students);
        students.find(|s| s.id == id)
    }

    /// Marks the students of `targets` for training.
    fn retarget(&mut self, targets: &BTreeMap<i64, Target>) {
        self.targets = targets
            .iter()
            .map(|(&id, &target)| TargetRow {
                id,
                target,
                name: self.grounded(id).map_or_default(|s| s.name.clone()),
                training: self.grounded(id).map(|s| s.training),
            })
            .collect();
    }

    /// Marks the students of `targets` and counts the plan for them.
    fn replan(&mut self, recognizer: &Recognizer, targets: &BTreeMap<i64, Target>) {
        self.retarget(targets);
        self.recount(recognizer);
    }

    /// Counts the plan: the marked students from its ground, against what is held as read now;
    /// and tells who was read trained otherwise since (see `Snapshot::plan_behind`).
    fn recount(&mut self, recognizer: &Recognizer) {
        let targets = self.targets();
        let students: Vec<StudentRow> = targets
            .keys()
            .filter_map(|&id| self.grounded(id).cloned())
            .collect();
        (self.plan, self.blueprints, self.plan_unknown) = recognizer.plan_rows(
            &targets,
            &students,
            &self.items,
            &self.equipment,
            self.credits,
        );
        self.procure = recognizer.procure_rows(
            &self.plan,
            &self.blueprints,
            &self.items,
            &self.shops,
            &now(),
        );
        let marked: Vec<i64> = targets.keys().copied().collect();
        self.plan_behind = self.ground.behind(&self.students, &marked);
    }

    /// Counts the tables by kind, the daily plays, the month-end plan and the training plan
    /// again from what was read.
    fn rework(&mut self, recognizer: &Recognizer) {
        self.kinds = recognizer.kinds(&self.items, &self.equipment);
        self.work = recognizer.work_rows(&self.items, &self.equipment, self.credits);
        self.hard = recognizer.hard(&self.items, &self.students, &self.reserved);
        let held = |id| crate::good_held(id, &self.items, &self.equipment, self.credits);
        self.month_end = recognizer.month_end(&self.shops, &self.students, held, &self.reserved);
        self.recount(recognizer);
    }

    /// What is kept of the window.
    fn kept(&self) -> Kept {
        let counts = |rows: &[Row]| rows.iter().map(|r| (r.id, r.count)).collect();
        Kept {
            items: counts(&self.items),
            equipment: counts(&self.equipment),
            students: self.students.iter().map(|s| (s.id, s.training)).collect(),
            credits: self.credits,
            shops: self
                .shops
                .iter()
                .map(|s| (s.name.clone(), s.shelf()))
                .collect(),
            targets: self.targets(),
            reserved: self.reserved.clone(),
            read_at: self.read_at.clone(),
        }
    }

    /// Everything read, as YAML headed by `stamp`, and the cards reserved.
    pub fn yaml(&self, stamp: &str) -> String {
        let named = |id: i64| {
            self.shops
                .iter()
                .flat_map(|s| &s.goods)
                .find(|g| g.id == id)
                .map(|g| g.name.clone())
        };
        export::yaml(
            stamp,
            &self.read_at,
            self.credits,
            &self.students,
            &self.items,
            &self.equipment,
            &self.shops,
        ) + &export::reserved_yaml(&self.reserved, named)
    }
}

/// Keeps what the window shows in both places.
fn keep_in(places: &Places, snapshot: &Snapshot) -> Result<(), String> {
    keep::save(&places.state, &snapshot.kept())?;
    keep::write(&places.latest, snapshot.yaml(&now()).as_bytes())
}

impl Snapshot {
    /// Takes in what the watcher reports: its status, and what it read or where the phone,
    /// the streaming app or the game now stands. What was read is counted again and kept.
    pub fn apply(
        &mut self,
        recognizer: &Recognizer,
        places: &Places,
        status: &Status,
        update: Option<Update>,
    ) {
        self.status = status.clone();
        let Some(update) = update else { return };
        let read = Some(now());
        match update {
            Update::Phone(link) => return self.phone = link,
            Update::Cast(cast) => return self.cast = cast,
            Update::Place(place) => return self.place = place,
            Update::ListProgress(_)
            | Update::ShopView(_)
            | Update::Scrimmage(_)
            | Update::Commission(_)
            | Update::Mission(_)
            | Update::Bounty(_)
            | Update::Schedule(_)
            | Update::ScheduleChosen(_)
            | Update::ScheduleRooms(_) => return,
            Update::List(List::Items, rows) => {
                self.items = rows;
                self.read_at.items = read;
            }
            Update::List(List::Equipment, rows) => {
                self.equipment = rows;
                self.read_at.equipment = read;
            }
            Update::Students(rows) => {
                self.students = rows;
                self.read_at.students = read;
            }
            Update::Credits(credits) => {
                self.credits = Some(credits);
                self.read_at.credits = read;
            }
            // Each shop carries when it was read.
            Update::Shops(rows) => self.shops = rows,
        }
        self.rework(recognizer);
        self.keep_error = keep_in(places, self)
            .err()
            .map(|e| format!("読み取り結果を保存できませんでした: {e}"));
    }
}

/// The app's version and the newer one the latest release brings, if any;
/// whether the app takes it itself, or opens the release page (macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub current: String,
    pub latest: Option<String>,
    pub installs: bool,
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Asks GitHub for the latest release (see `update`); blocks on the network.
pub fn check_update() -> Result<UpdateCheck, String> {
    let tag = update::latest()?;
    Ok(UpdateCheck {
        current: format!("v{VERSION}"),
        latest: tag
            .and_then(|tag| update::update_of(&tag, VERSION))
            .map(|u| u.version),
        installs: cfg!(windows),
    })
}

/// Puts the latest release in place of the running exe (Windows); blocks on the network.
/// The caller starts the new exe and ends this one.
#[cfg(windows)]
pub fn apply_update() -> Result<(), String> {
    let tag = update::latest()?;
    let update = tag
        .and_then(|tag| update::update_of(&tag, VERSION))
        .ok_or("最新のバージョンです")?;
    update::install(&update)
}

/// Opens the latest release's page: the app cannot replace itself here.
#[cfg(not(windows))]
pub fn apply_update() -> Result<(), String> {
    update::open_page()
}

/// Starts the exe now in place (the new version) and ends this one at once, as Tauri's restart
/// did: asked to quit through its event loop instead (`App::quit`), the old version once kept its
/// window open beside the new one (2026-11-07). What the app keeps is written whole or not at all
/// (`keep::write`), and the caller has put Windows' cursor back.
pub fn restart() -> ! {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).spawn();
    }
    std::process::exit(0);
}

/// Lightweight watcher state updated frequently (status ticks, place, live shop card layout,
/// phone, cast) without cloning the full `Snapshot` data tables.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub status: Status,
    pub place: Option<Place>,
    pub list_progress: Option<ListProgress>,
    pub shop_view: Option<ShopView>,
    pub scrimmage: Option<ScrimmageSeen>,
    pub commission: Option<CommissionSeen>,
    pub mission: Option<MissionSeen>,
    pub bounty: Option<BountySeen>,
    pub schedule: Option<ScheduleSeen>,
    pub schedule_chosen: Option<ScheduleChosenSeen>,
    pub schedule_rooms: Option<ScheduleRoomsSeen>,
    pub phone: Link,
    pub cast: Cast,
}

impl Live {
    fn from_snapshot(snapshot: &Snapshot) -> Self {
        Self {
            status: snapshot.status.clone(),
            place: snapshot.place,
            list_progress: None,
            shop_view: None,
            scrimmage: None,
            commission: None,
            mission: None,
            bounty: None,
            schedule: None,
            schedule_chosen: None,
            schedule_rooms: None,
            phone: snapshot.phone.clone(),
            cast: snapshot.cast.clone(),
        }
    }

    fn sync_from_snapshot(&mut self, snapshot: &Snapshot) {
        self.status = snapshot.status.clone();
        self.place = snapshot.place;
        self.phone = snapshot.phone.clone();
        self.cast = snapshot.cast.clone();
    }

    fn clear_overlays(&mut self) {
        self.list_progress = None;
        self.shop_view = None;
        self.scrimmage = None;
        self.commission = None;
        self.mission = None;
        self.bounty = None;
        self.schedule = None;
        self.schedule_chosen = None;
        self.schedule_rooms = None;
    }

    fn retain_overlays_for(&mut self, place: Option<Place>) {
        if place.is_some() {
            self.list_progress = None;
        }
        if self.shop_view.as_ref().is_some_and(|view| {
            place != Some(Place::Shop(view.shop)) && place != Some(Place::Screen(view.shop))
        }) {
            self.shop_view = None;
        }
        if place != Some(Place::Screen(crate::scrimmage::TITLE)) {
            self.scrimmage = None;
        }
        if place != Some(Place::Screen(crate::commission::TITLE)) {
            self.commission = None;
        }
        if place != Some(Place::Screen(crate::bounty::TITLE)) {
            self.bounty = None;
        }
        if place != Some(Place::Screen(crate::schedule::TITLE)) {
            self.schedule = None;
        }
        if self
            .schedule_chosen
            .as_ref()
            .is_some_and(|chosen| place != Some(Place::Schedule(chosen.school)))
        {
            self.schedule_chosen = None;
        }
        if self
            .schedule_rooms
            .as_ref()
            .is_some_and(|rooms| place != Some(Place::Schedule(rooms.school)))
        {
            self.schedule_rooms = None;
        }
        // Keep `self.mission` when `place == None` (the 任務 screen has no `Place` whenever no
        // campaign is active); clear it only when entering another named screen.
        if matches!(
            place,
            Some(p)
                if p != Place::Screen(crate::mission::NORMAL_SCREEN)
                    && p != Place::Screen(crate::work::HARD)
        ) {
            self.mission = None;
        }
    }
}

fn counts_from_snapshot(snapshot: &Snapshot) -> DataCounts {
    DataCounts {
        items: snapshot.items.len(),
        equipment: snapshot.equipment.len(),
        shops: snapshot.shops.len(),
        students: snapshot.students.len(),
        credits: snapshot.credits,
    }
}

/// What the window works with: the snapshot the watcher keeps current, and what the
/// window's commands need. Every change is signalled, so the window takes the new snapshot.
pub struct Core {
    latest: Mutex<Arc<Snapshot>>,
    live: Mutex<Live>,
    live_state: LiveState,
    overlay_state: Arc<OverlayState>,
    /// Dedicated Windows overlay host thread; none in headless unit tests.
    overlay_host: Option<OverlayHost>,
    recognizer: Arc<Recognizer>,
    pub places: Places,
    /// Windows' arrow cursor in the colour chosen; none where it is left alone (the tests).
    highlight: Option<Highlight>,
    watcher: OnceLock<watch::Watcher>,
    changed: UnboundedSender<()>,
}

impl Core {
    /// The window's data as it starts from what was `kept` (and why it could not be, if so);
    /// with `cursor`, desktop integrations (Windows cursor highlight and transparent overlay
    /// host) are enabled.
    pub fn new(
        recognizer: Arc<Recognizer>,
        places: Places,
        kept: &Kept,
        keep_error: Option<String>,
        changed: UnboundedSender<()>,
        cursor: bool,
    ) -> Self {
        let starting = Snapshot::starting(&recognizer, kept, keep_error);
        let live = Live::from_snapshot(&starting);
        let live_state = LiveState::new();
        live_state.set_counts(counts_from_snapshot(&starting));
        let overlay_state = OverlayState::new(false);
        live_state.set_overlay_compositor(Some(overlay_state.compositor()));
        let overlay_host =
            cursor.then(|| OverlayHost::start(Arc::clone(&overlay_state), live_state.clone()));
        Self {
            latest: Mutex::new(Arc::new(starting)),
            live: Mutex::new(live),
            live_state,
            overlay_state,
            overlay_host,
            recognizer,
            places,
            highlight: cursor.then(Highlight::start),
            watcher: OnceLock::new(),
            changed,
        }
    }

    /// Shared live observation handle for on-demand MCP state and screenshot queries.
    pub fn live_state(&self) -> LiveState {
        self.live_state.clone()
    }

    /// Shared overlay state handle for screen guide producers to publish or clear marks.
    pub fn overlay_state(&self) -> Arc<OverlayState> {
        Arc::clone(&self.overlay_state)
    }

    /// Starts reading the game (its phone's key and the phone paired sit beside what is kept).
    pub fn watch(self: &Arc<Self>, kept: Kept, phone_dir: PathBuf) {
        let core = Arc::downgrade(self);
        let watcher = watch::start_observing(
            self.recognizer.clone(),
            kept,
            phone_dir,
            self.live_state.clone(),
            move |status, update| {
                if let Some(core) = core.upgrade() {
                    core.apply_watch_update(status, update);
                }
            },
        );
        let _ = self.watcher.set(watcher);
    }

    /// Updates lightweight live overlay state without triggering a GPUI window repaint.
    fn update_live_overlay(&self, status: &Status, apply: impl FnOnce(&mut Live)) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.status = status.clone();
        apply(&mut live);
        drop(live);
        self.refresh_overlay();
    }

    /// Applies one watcher status or data notification to `Core` and refreshes the Windows
    /// transparent overlay immediately.
    pub fn apply_watch_update(&self, status: &Status, update: Option<Update>) {
        match update {
            None => {
                self.update_live_overlay(status, |live| {
                    if matches!(
                        status,
                        Status::NoGame
                            | Status::NoSource
                            | Status::Paused
                            | Status::TooSmall
                            | Status::Failed { .. }
                    ) {
                        live.clear_overlays();
                    }
                });
                let _ = self.changed.unbounded_send(());
            }
            Some(Update::Place(place)) => {
                self.update_live_overlay(status, |live| {
                    live.place = place;
                    live.retain_overlays_for(place);
                });
                let _ = self.changed.unbounded_send(());
            }
            Some(Update::ListProgress(progress)) => {
                self.update_live_overlay(status, |live| live.list_progress = progress);
            }
            Some(Update::ShopView(view)) => {
                self.update_live_overlay(status, |live| live.shop_view = Some(view));
            }
            Some(Update::Scrimmage(seen)) => {
                self.update_live_overlay(status, |live| live.scrimmage = seen);
            }
            Some(Update::Commission(seen)) => {
                self.update_live_overlay(status, |live| live.commission = seen);
            }
            Some(Update::Mission(seen)) => {
                self.update_live_overlay(status, |live| live.mission = seen);
            }
            Some(Update::Bounty(seen)) => {
                self.update_live_overlay(status, |live| live.bounty = seen);
            }
            Some(Update::Schedule(seen)) => {
                self.update_live_overlay(status, |live| live.schedule = seen);
            }
            Some(Update::ScheduleChosen(seen)) => {
                self.update_live_overlay(status, |live| live.schedule_chosen = seen);
            }
            Some(Update::ScheduleRooms(seen)) => {
                self.update_live_overlay(status, |live| live.schedule_rooms = seen);
            }
            Some(Update::Phone(link)) => {
                self.update_live_overlay(status, |live| live.phone = link);
                let _ = self.changed.unbounded_send(());
            }
            Some(Update::Cast(cast)) => {
                self.update_live_overlay(status, |live| live.cast = cast);
                let _ = self.changed.unbounded_send(());
            }
            Some(data_update) => {
                self.update(|snapshot, core| {
                    snapshot.apply(&core.recognizer, &core.places, status, Some(data_update));
                });
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Arc<Snapshot>> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the snapshot and signals it.
    pub fn update<T>(&self, change: impl FnOnce(&mut Snapshot, &Self) -> T) -> T {
        let mut guard = self.lock();
        let snapshot = Arc::make_mut(&mut guard);
        {
            let live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            snapshot.status = live.status.clone();
            snapshot.place = live.place;
            snapshot.phone = live.phone.clone();
            snapshot.cast = live.cast.clone();
        }
        let result = change(snapshot, self);
        let counts = counts_from_snapshot(snapshot);
        {
            let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            live.sync_from_snapshot(snapshot);
        }
        drop(guard);
        self.live_state.set_counts(counts);
        self.refresh_overlay();
        let _ = self.changed.unbounded_send(());
        result
    }

    /// What the snapshot is counted with.
    pub fn recognizer(&self) -> &Recognizer {
        &self.recognizer
    }

    /// The shared snapshot now (zero-copy `Arc` clone).
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.lock())
    }

    /// The lightweight live watcher state now.
    pub fn live(&self) -> Live {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Marks the student `id` for training up to `target`, or unmarks them
    /// (`None`); the plan follows and is kept.
    pub fn set_target(&self, id: i64, target: Option<Target>) -> Result<(), String> {
        self.update(|snapshot, core| {
            let mut targets = snapshot.targets();
            match target {
                Some(target) => targets.insert(id, target),
                None => targets.remove(&id),
            };
            snapshot.replan(&core.recognizer, &targets);
            let kept = keep_in(&core.places, snapshot);
            snapshot.keep_error = kept
                .as_ref()
                .err()
                .map(|e| format!("読み取り結果を保存できませんでした: {e}"));
            kept
        })
    }

    /// Reserves a month-end shop's `card`, or takes the reservation back; kept.
    pub fn set_reserved(&self, card: Reserve, reserved: bool) -> Result<(), String> {
        self.update(|snapshot, core| {
            if reserved {
                snapshot.reserved.insert(card);
            } else {
                snapshot.reserved.remove(&card);
            }
            snapshot.rework(&core.recognizer);
            let kept = keep_in(&core.places, snapshot);
            snapshot.keep_error = kept
                .as_ref()
                .err()
                .map(|e| format!("読み取り結果を保存できませんでした: {e}"));
            kept
        })
    }

    /// Takes the students as read now as the plan's ground and counts the plan again
    /// (the window's 再読込).
    pub fn reload_plan(&self) {
        self.update(|snapshot, core| {
            snapshot.reground();
            let targets = snapshot.targets();
            snapshot.replan(&core.recognizer, &targets);
        });
    }

    /// Saves everything read to `<Documents>\Aoi\aoi-<date>-<time>.yaml`, readable lists
    /// and the line `restore` reads; the path written, or why it could not be.
    pub fn export(&self) -> Result<String, String> {
        let snapshot = self.snapshot();
        let path = self
            .places
            .exports
            .join(format!("aoi-{}.yaml", keep::file_stamp()));
        let saved = snapshot.yaml(&now()) + &export::state(&snapshot.kept());
        keep::write(&path, saved.as_bytes())?;
        Ok(path.display().to_string())
    }

    /// The files saved (see `export`), by name, the newest first.
    pub fn saved(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.places.exports)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                name.starts_with("aoi-")
                    && std::path::Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"))
            })
            .collect();
        names.sort_by(|a, b| b.cmp(a));
        names
    }

    /// Puts back what the saved file `name` kept, for the app to start again over: the
    /// reading is paused first, so nothing read meanwhile is kept over it. A file that is no
    /// save changes nothing; why not.
    pub fn restore(&self, name: &str) -> Result<(), String> {
        let path = self.places.exports.join(name);
        let saved =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let kept = export::restore(&saved)?;
        self.set_paused(true);
        keep::save(&self.places.state, &kept)
    }

    /// Whether reading is currently paused.
    pub fn is_paused(&self) -> bool {
        self.live_state.snapshot().paused || matches!(self.live().status, Status::Paused)
    }

    /// Pauses reading the game, or resumes it; the status tells which.
    pub fn set_paused(&self, paused: bool) {
        self.live_state.set_paused(paused);
        self.overlay_state.notify();
        {
            let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if paused {
                live.status = Status::Paused;
                live.clear_overlays();
            } else if matches!(live.status, Status::Paused) {
                live.status = if self.live_state.snapshot().window.found {
                    Status::OtherScreen
                } else {
                    Status::NoGame
                };
            }
        }
        self.refresh_overlay();
        let _ = self.changed.unbounded_send(());
        if let Some(watcher) = self.watcher.get() {
            watcher.pause(paused);
        }
    }

    /// Reads back the latest captured game frame on demand (for MCP screenshot capture).
    pub fn latest_frame(&self) -> Option<image::RgbImage> {
        self.watcher.get().and_then(watch::Watcher::latest_frame)
    }

    /// Shows a QR code to pair a phone with, and with `usb` takes one plugged in
    /// too (see `android::Phone::pair`); the snapshot carries it.
    pub fn pair_phone(&self, usb: bool) {
        if let Some(watcher) = self.watcher.get() {
            watcher.phone().pair(usb);
        }
    }

    /// Connects to the paired phone, or leaves it unconnected.
    pub fn connect_phone(&self, connect: bool) {
        if let Some(watcher) = self.watcher.get() {
            if connect {
                watcher.phone().connect();
            } else {
                watcher.phone().stop();
            }
        }
    }

    /// Waits for a streaming app under a new key, or stops waiting; the snapshot
    /// carries where it stands.
    pub fn wait_for_stream(&self, wait: bool) {
        if let Some(watcher) = self.watcher.get() {
            if wait {
                watcher.cast().start();
            } else {
                watcher.cast().stop();
            }
        }
    }

    /// Puts the arrow in `palette` in for Windows' arrow cursor, or Windows' own back
    /// (none); whether the cursor can be changed here (Windows only).
    pub fn set_cursor(&self, palette: Option<Palette>) -> bool {
        if let Some(highlight) = &self.highlight {
            highlight.set(palette);
        }
        cfg!(windows)
    }

    /// Enables or disables the Windows transparent game overlay immediately; returns whether
    /// the overlay is supported on this platform (Windows only).
    pub fn set_overlay(&self, enabled: bool) -> bool {
        self.overlay_state.set_enabled(enabled);
        self.refresh_overlay();
        cfg!(windows)
    }

    /// Recomputes and publishes Tactical HUD overlay marks for the currently active screen.
    ///
    /// Enforces Windows-only gating and clears marks whenever the overlay is disabled, paused,
    /// receiving from Android/RTMP, or outside an active supported game screen.
    pub fn refresh_overlay(&self) {
        let marks = self.compute_overlay_marks();
        self.overlay_state.set_marks(marks);
    }

    fn compute_overlay_marks(&self) -> Vec<Mark> {
        if !cfg!(windows) || !self.overlay_state.enabled() {
            return Vec::new();
        }
        let live = self
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if self.live_state.snapshot().paused
            || matches!(
                live.status,
                Status::NoGame
                    | Status::NoSource
                    | Status::Paused
                    | Status::TooSmall
                    | Status::Failed { .. }
            )
            || matches!(live.phone, Link::Streaming { .. })
            || matches!(live.cast, Cast::Receiving { .. })
        {
            return Vec::new();
        }
        let snapshot = self.snapshot();
        guide::for_screen(
            &snapshot,
            live.place,
            ScreenViews {
                list_progress: live.list_progress.as_ref(),
                shop: live.shop_view.as_ref(),
                scrimmage: live.scrimmage.as_ref(),
                commission: live.commission.as_ref(),
                mission: live.mission.as_ref(),
                bounty: live.bounty.as_ref(),
                schedule: live.schedule.as_ref(),
                schedule_chosen: live.schedule_chosen.as_ref(),
                schedule_rooms: live.schedule_rooms.as_ref(),
            },
        )
    }

    /// Whether the transparent overlay setting is currently enabled.
    pub fn overlay_enabled(&self) -> bool {
        self.overlay_state.enabled()
    }

    /// Replaces the currently displayed Tactical HUD overlay marks.
    pub fn set_overlay_marks(&self, marks: Vec<Mark>) {
        self.overlay_state.set_marks(marks);
    }

    /// Updates the currently observed item/equipment list visit progress and refreshes the overlay.
    pub fn set_list_progress(&self, progress: Option<ListProgress>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.list_progress == progress {
            return;
        }
        live.list_progress = progress;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed 学園交流会 (Scrimmage) screen and refreshes the overlay.
    pub fn set_scrimmage_seen(&self, seen: Option<ScrimmageSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.scrimmage == seen {
            return;
        }
        live.scrimmage = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed 特別依頼 (Special Commission) screen and refreshes the overlay.
    pub fn set_commission_seen(&self, seen: Option<CommissionSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.commission == seen {
            return;
        }
        live.commission = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed 任務 (Mission) screen and refreshes the overlay.
    pub fn set_mission_seen(&self, seen: Option<MissionSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.mission == seen {
            return;
        }
        live.mission = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed 指名手配 (Bounty) Location Select screen and refreshes the overlay.
    pub fn set_bounty_seen(&self, seen: Option<BountySeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.bounty == seen {
            return;
        }
        live.bounty = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed スケジュール (Schedule) Location Select screen and refreshes the overlay.
    pub fn set_schedule_seen(&self, seen: Option<ScheduleSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.schedule == seen {
            return;
        }
        live.schedule = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed スケジュールを選択 (chosen schedule location) screen and refreshes the overlay.
    pub fn set_schedule_chosen_seen(&self, seen: Option<ScheduleChosenSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.schedule_chosen == seen {
            return;
        }
        live.schedule_chosen = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Updates the currently observed 「すべてのスケジュール」 (All Schedules) room dialog and refreshes the overlay.
    pub fn set_schedule_rooms_seen(&self, seen: Option<ScheduleRoomsSeen>) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if live.schedule_rooms == seen {
            return;
        }
        live.schedule_rooms = seen;
        drop(live);
        self.refresh_overlay();
    }

    /// Returns a copy of the currently registered Tactical HUD overlay marks.
    pub fn overlay_marks(&self) -> Vec<Mark> {
        self.overlay_state.marks()
    }
}

impl Drop for Core {
    /// Windows' own cursor back and overlay hidden as the app ends.
    fn drop(&mut self) {
        self.overlay_host = None;
        if let Some(highlight) = &self.highlight {
            highlight.set(None);
        }
    }
}

/// The app's identifier, the name of its data folder.
pub const IDENTIFIER: &str = "io.github.miyabisun.bluearchive-aoi";

/// Where the app keeps what it read, its settings and its exports: the app's data folder
/// (`%APPDATA%\io.github.miyabisun.bluearchive-aoi` on Windows, where the Tauri versions kept
/// them) and `Documents\Aoi`.
///
/// `AOI_DATA_DIR` puts all of them in that folder instead (`state.json`, `settings.json`, the
/// exports under `Aoi`): to start the app on a copy of a user's `state.json` without touching
/// the user's own, as the screens are compared before and after a change.
pub fn places() -> Result<Places, String> {
    let (data, documents) = if let Some(dir) = std::env::var_os("AOI_DATA_DIR") {
        let dir = PathBuf::from(dir);
        (dir.clone(), dir.join("Aoi"))
    } else {
        (
            dirs::data_dir()
                .ok_or("アプリのデータの置き場所が分かりません")?
                .join(IDENTIFIER),
            dirs::document_dir()
                .ok_or("ドキュメントフォルダが分かりません")?
                .join("Aoi"),
        )
    };
    Ok(Places {
        state: data.join("state.json"),
        latest: documents.join("aoi.yaml"),
        settings: data.join("settings.json"),
        exports: documents,
    })
}

/// What was kept, and why it could not be brought back, if so (the file then set aside, see
/// `keep::load_or_set_aside`).
pub fn load_kept(recognizer: &Recognizer, places: &Places) -> (Kept, Option<String>) {
    let (mut kept, trouble) = keep::load_or_set_aside(&places.state, &keep::file_stamp());
    kept.renumber(recognizer.renamed());
    let trouble = trouble.map(|e| format!("前回の読み取り結果を読み戻せませんでした: {e}"));
    (kept, trouble)
}

pub fn run() {
    update::clean_up();
    let recognizer = Arc::new(Recognizer::embedded().expect("the built-in data is broken"));
    let places = places().expect("the app's folders are known");
    crate::ui::run(recognizer, places);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_snapshot_shares_arc_without_deep_copy() {
        let recognizer = Arc::new(Recognizer::embedded().expect("embedded data loads"));
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let dir = std::env::temp_dir().join(format!("aoi-app-test-{}", std::process::id()));
        let places = Places {
            state: dir.join("state.json"),
            latest: dir.join("aoi.yaml"),
            settings: dir.join("settings.json"),
            exports: dir,
        };
        let core = Core::new(recognizer, places, &Kept::default(), None, tx, false);
        let a = core.snapshot();
        let b = core.snapshot();
        assert!(
            Arc::ptr_eq(&a, &b),
            "repeated Core::snapshot() calls must share the same Arc without deep cloning"
        );
    }

    #[test]
    fn core_live_state_tracks_counts_and_paused_transitions() {
        let recognizer = Arc::new(Recognizer::embedded().expect("embedded data loads"));
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let dir = std::env::temp_dir().join(format!("aoi-app-live-test-{}", std::process::id()));
        let places = Places {
            state: dir.join("state.json"),
            latest: dir.join("aoi.yaml"),
            settings: dir.join("settings.json"),
            exports: dir,
        };
        let mut kept = Kept::default();
        let first_item = recognizer.catalog(List::Items).entries()[0].id;
        kept.items
            .insert(first_item, crate::quantity::Count::Exact(10));
        kept.credits = Some(500_000);
        let core = Core::new(recognizer, places, &kept, None, tx, false);
        let live = core.live_state();
        let json = live.state_json();
        assert_eq!(json["counts"]["items"], 1, "initial kept item count synced");
        assert_eq!(json["counts"]["credits"], 500_000, "initial credits synced");
        assert_eq!(json["paused"], false, "not paused initially");

        core.set_paused(true);
        let paused = live.state_json();
        assert_eq!(paused["status"], "paused", "set_paused updates live status");
        assert_eq!(paused["paused"], true, "set_paused updates paused flag");

        core.set_paused(false);
        assert_eq!(
            live.state_json()["paused"],
            false,
            "resuming clears paused flag"
        );
    }

    #[test]
    fn core_registers_overlay_compositor_and_syncs_toggle_and_marks() {
        use crate::{
            guide::{Align, Role, Shape},
            http_mcp::{LiveTools, McpRouter},
            live::{CaptureSource, FrameSource},
        };
        use image::{Rgb, RgbImage};
        use serde_json::json;

        struct FixedFrame(RgbImage);
        impl FrameSource for FixedFrame {
            fn capture_game(&self) -> Result<Option<RgbImage>, String> {
                Ok(Some(self.0.clone()))
            }

            fn has_frame(&self) -> bool {
                true
            }
        }

        let (core, _dir, _rx) = raw_overlay_test_core("overlay-test", &Kept::default());
        let live = core.live_state();
        let base = RgbImage::from_pixel(1920, 1080, Rgb([10, 20, 30]));
        live.set_frame_source(Some(Arc::new(FixedFrame(base.clone()))));
        live.note_source_found(
            CaptureSource::Window,
            Some((0, 0)),
            Some((1920, 1080)),
            true,
        );

        assert!(!core.overlay_enabled(), "overlay disabled by default");
        assert!(!live.overlay_active(), "inactive while overlay is disabled");

        assert_eq!(
            core.set_overlay(true),
            cfg!(windows),
            "set_overlay reports Windows platform support"
        );
        assert!(core.overlay_enabled(), "overlay enabled");
        assert!(!live.overlay_active(), "inactive while marks are empty");

        core.set_overlay_marks(vec![
            Mark::ranked_frame(
                (400.0, 300.0, 620.0, 480.0),
                Shape::Slanted,
                Role::Urgent,
                1,
            ),
            Mark::plate(
                (700.0, 350.0),
                40.0,
                Align::Left,
                Role::Recommend,
                "5.0人分",
            ),
        ]);
        assert!(live.overlay_active(), "active once marks are registered");
        assert_eq!(core.overlay_marks().len(), 2, "two marks retained");

        // Verify end-to-end MCP `capture_screenshot(target="overlay")` returns overlay_active: true.
        let router = McpRouter::new().with_provider(Arc::new(LiveTools::new(live.clone())));
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "capture_screenshot",
                "arguments": { "target": "overlay", "output": "inline", "format": "png" }
            }
        });
        let resp = router.handle_json_rpc(req.to_string().as_bytes());
        assert_eq!(resp.status, 200, "MCP capture_screenshot succeeds");
        let parsed: serde_json::Value =
            serde_json::from_slice(&resp.body).expect("valid MCP JSON response");
        let meta_str = parsed["result"]["content"][1]["text"]
            .as_str()
            .expect("meta text block present");
        let meta: serde_json::Value = serde_json::from_str(meta_str).expect("valid meta JSON");
        assert_eq!(meta["overlay_active"], true, "MCP reports active overlay");
        assert_eq!(
            meta["overlay"]["mark_count"], 2,
            "MCP metadata carries rendered mark count"
        );

        // Verify compositing actually painted pixels onto the base frame on Windows.
        let composed = live.composite_overlay(base.clone(), &live.snapshot());
        assert!(composed.overlay_active, "direct composite reports active");
        if cfg!(windows) {
            assert_ne!(
                composed.image, base,
                "Direct2D offscreen composite alters pixels where marks are drawn"
            );
        }

        // Toggling overlay OFF deactivates composition immediately.
        assert_eq!(
            core.set_overlay(false),
            cfg!(windows),
            "set_overlay reports Windows platform support"
        );
        assert!(!core.overlay_enabled(), "overlay disabled");
        assert!(
            !live.overlay_active(),
            "live overlay inactive when disabled"
        );
        let off = live.composite_overlay(base.clone(), &live.snapshot());
        assert!(!off.overlay_active, "composition skipped when OFF");
        assert_eq!(off.image, base, "base frame returned unchanged when OFF");
    }

    fn raw_overlay_test_core(
        tag: &str,
        kept: &Kept,
    ) -> (Core, PathBuf, futures::channel::mpsc::UnboundedReceiver<()>) {
        let recognizer = Arc::new(Recognizer::embedded().expect("embedded data loads"));
        let (tx, rx) = futures::channel::mpsc::unbounded();
        let dir = std::env::temp_dir().join(format!("aoi-app-{tag}-{}", std::process::id()));
        let places = Places {
            state: dir.join("state.json"),
            latest: dir.join("aoi.yaml"),
            settings: dir.join("settings.json"),
            exports: dir.clone(),
        };
        let core = Core::new(recognizer, places, kept, None, tx, false);
        (core, dir, rx)
    }

    fn shop_overlay_test_core(
        tag: &str,
        kept: &Kept,
    ) -> (Core, PathBuf, futures::channel::mpsc::UnboundedReceiver<()>) {
        let (core, dir, rx) = raw_overlay_test_core(tag, kept);
        core.set_overlay(true);
        (core, dir, rx)
    }

    fn load_souryokusen_fixture() -> crate::shop::Seen {
        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/shops/souryokusen-2-eval.png");
        let img = image::open(&fixture)
            .expect("souryokusen fixture loads")
            .to_rgb8();
        let seen = recognizer
            .read_shop(&img)
            .expect("recognizer reads souryokusen shop fixture");
        assert_eq!(seen.shop, "総力戦", "fixture reads as 総力戦");
        assert!(seen.cards.len() >= 2, "fixture extracts visible cards");
        for card in &seen.cards {
            let (x0, y0, x1, y1) = card.buy_area;
            assert!(
                x0 >= 930.0 && x1 <= 1840.0 && y0 >= 400.0 && y1 <= 960.0 && x1 > x0 && y1 > y0,
                "card buy_area lies inside product grid in 1920x1080 space: {:?}",
                card.buy_area
            );
        }
        seen
    }

    #[test]
    fn core_shop_overlay_tracks_scroll_and_reservations() {
        use crate::{guide::Mark, shop::Shelf, watch::Screen};

        let seen = load_souryokusen_fixture();
        let kept = Kept {
            credits: Some(50_000_000),
            shops: BTreeMap::from([(
                seen.shop.to_owned(),
                Shelf {
                    read_at: "2026-12-06 10:00:00".to_owned(),
                    offers: seen.offers.clone(),
                    held: seen.held.clone(),
                },
            )]),
            ..Kept::default()
        };
        let (core, dir, _rx) = shop_overlay_test_core("shop-scroll", &kept);
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 60.0,
            dropped: 0,
        };

        let view = ShopView {
            shop: seen.shop,
            cards: seen.cards.clone(),
        };
        core.apply_watch_update(&active_shop, Some(Update::ShopView(view)));
        core.apply_watch_update(
            &active_shop,
            Some(Update::Place(Some(Place::Shop("総力戦")))),
        );
        assert!(
            core.overlay_marks().is_empty(),
            "month-end shop with no reservations produces no overlay marks"
        );

        let (first, second) = (&seen.cards[0], &seen.cards[1]);
        let r1 = Reserve {
            shop: "総力戦".to_owned(),
            id: first.id,
            coin: first.coin.clone(),
        };
        let r2 = Reserve {
            shop: "総力戦".to_owned(),
            id: second.id,
            coin: second.coin.clone(),
        };
        core.set_reserved(r1, true)
            .expect("first reservation saves");
        core.set_reserved(r2.clone(), true)
            .expect("second reservation saves");

        let marks = core.overlay_marks();
        if cfg!(windows) {
            assert_eq!(marks.len(), 3, "1 list + 2 purchase button frames");
            assert!(
                matches!(&marks[1], Mark::Frame { area, .. } if *area == first.buy_area)
                    && matches!(&marks[2], Mark::Frame { area, .. } if *area == second.buy_area),
                "highlight frames track live buy_area rects"
            );
        } else {
            assert!(marks.is_empty(), "non-Windows builds omit overlay marks");
        }

        let mut scrolled_cards = seen.cards.clone();
        for c in &mut scrolled_cards {
            c.buy_area.1 -= 45.0;
            c.buy_area.3 -= 45.0;
        }
        let scrolled_first = scrolled_cards[0].buy_area;
        core.apply_watch_update(
            &active_shop,
            Some(Update::ShopView(ShopView {
                shop: "総力戦",
                cards: scrolled_cards,
            })),
        );
        if cfg!(windows) {
            let shifted = core.overlay_marks();
            assert!(
                matches!(&shifted[1], Mark::Frame { area, .. } if *area == scrolled_first),
                "scroll update immediately moves highlight frame to shifted buy_area"
            );
        }

        core.set_reserved(r2, false)
            .expect("second unreservation saves");
        if cfg!(windows) {
            assert_eq!(
                core.overlay_marks().len(),
                2,
                "unreserving drops one frame immediately (1 list + 1 frame remaining)"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_shop_overlay_clears_on_screen_leave_and_gating() {
        use crate::{
            android::Via,
            guide::{CREDIT_ICON, Mark, NORMAL_SHOP_SCREEN, TOP_ORB_ICON},
            watch::Screen,
        };

        let kept = Kept {
            credits: Some(50_000_000),
            ..Kept::default()
        };
        let (core, dir, _rx) = shop_overlay_test_core("shop-gating", &kept);
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 60.0,
            dropped: 0,
        };
        let expected_on = if cfg!(windows) { 2 } else { 0 };

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(NORMAL_SHOP_SCREEN)))),
        );
        let normal = core.overlay_marks();
        assert_eq!(normal.len(), expected_on, "normal shop mark count");
        if cfg!(windows) {
            assert!(
                matches!(&normal[0], Mark::Plate { icon: Some(ic), .. } if ic == CREDIT_ICON)
                    && matches!(&normal[1], Mark::Plate { icon: Some(ic), .. } if ic == TOP_ORB_ICON),
                "normal shop plates carry credit and top enhancement orb icons"
            );
        }

        core.set_paused(true);
        assert!(core.overlay_marks().is_empty(), "paused clears marks");
        core.set_paused(false);
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(NORMAL_SHOP_SCREEN)))),
        );
        assert_eq!(core.overlay_marks().len(), expected_on, "resume restores");

        core.set_overlay(false);
        assert!(core.overlay_marks().is_empty(), "disable clears marks");
        core.set_overlay(true);
        assert_eq!(core.overlay_marks().len(), expected_on, "enable restores");

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Phone(Link::Streaming {
                device: "Pixel".to_owned(),
                via: Via::Usb,
            })),
        );
        assert!(core.overlay_marks().is_empty(), "Android disables overlay");
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Phone(Link::Unpaired)));
        assert_eq!(core.overlay_marks().len(), expected_on, "PC restores");

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Cast(Cast::Receiving {
                from: "Moblin".to_owned(),
                sideways: false,
            })),
        );
        assert!(core.overlay_marks().is_empty(), "RTMP disables overlay");
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Cast(Cast::Off)));

        core.apply_watch_update(
            &active_shop,
            Some(Update::Place(Some(Place::Shop("カケラ(文字)")))),
        );
        assert!(
            core.overlay_marks().is_empty(),
            "カケラ(文字) without visible ShopView clears marks"
        );
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Place(None)));
        assert!(core.overlay_marks().is_empty(), "leaving shop clears marks");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_scrimmage_overlay_updates_on_screen_and_snapshot_changes() {
        use crate::scrimmage::{ACADEMY_CARDS, ScrimmageScreen};

        let (core, dir, _rx) = shop_overlay_test_core("scrimmage", &Kept::default());
        assert_eq!(core.overlay_marks(), Vec::new());

        // Enter Academy Select with 6 tickets -> 3 plates + 1 urgent frame on SchoolRow::first.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Scrimmage(Some(ScrimmageSeen {
                screen: ScrimmageScreen::AcademySelect {
                    cards: ACADEMY_CARDS,
                },
                tickets: Some(6),
            }))),
        );
        let initial_marks = core.overlay_marks();
        let expected_count = if cfg!(windows) { 4 } else { 0 };
        assert_eq!(
            initial_marks.len(),
            expected_count,
            "3 school plates + 1 urgent frame on Windows"
        );

        // Snapshot update (e.g., equipment stock read) refreshes overlay marks automatically.
        core.update(|snapshot, core| {
            let mut tally = Tally::default();
            // Add Trinity weapon parts (id 13 = Titanium Spring) so its n人分 changes.
            tally.take(13, crate::quantity::Count::Exact(500));
            snapshot.equipment = core.recognizer.rows(List::Equipment, &tally);
            snapshot.rework(&core.recognizer);
        });
        let refreshed_marks = core.overlay_marks();
        assert_eq!(refreshed_marks.len(), expected_count);
        if cfg!(windows) {
            assert_ne!(
                refreshed_marks, initial_marks,
                "Snapshot update must refresh scrimmage n人分 overlay plates"
            );
        }

        // Leaving scrimmage clears overlay marks cleanly.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Scrimmage(None)));
        assert_eq!(
            core.overlay_marks(),
            Vec::new(),
            "leaving scrimmage must clear overlay marks"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_commission_overlay_updates_without_gpui_repaint_and_clears_on_leave() {
        use crate::{
            commission::{CommissionScreen, REQUEST_CARDS, REQUEST_ILLUSTRATIONS},
            guide::{CREDIT_ICON, Mark, Role, Shape, TOP_REPORT_ICON},
        };

        let kept = Kept {
            credits: Some(50_000_000),
            ..Kept::default()
        };
        let (core, dir, mut rx) = shop_overlay_test_core("commission", &kept);
        assert_eq!(core.overlay_marks(), Vec::new());

        // 1) Request Select emits 2 icon+n人分 plates without firing GPUI repaint (`changed`).
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Commission(Some(CommissionSeen {
                screen: CommissionScreen::RequestSelect {
                    cards: REQUEST_CARDS,
                    illustrations: REQUEST_ILLUSTRATIONS,
                },
            }))),
        );
        assert!(
            rx.try_recv().is_err(),
            "Update::Commission must NOT trigger GPUI window repaint"
        );
        let initial_marks = core.overlay_marks();
        let expected_req = if cfg!(windows) { 2 } else { 0 };
        assert_eq!(initial_marks.len(), expected_req);
        if cfg!(windows) {
            assert!(
                matches!(&initial_marks[0], Mark::Plate { icon: Some(ic), .. } if ic == TOP_REPORT_ICON)
                    && matches!(&initial_marks[1], Mark::Plate { icon: Some(ic), .. } if ic == CREDIT_ICON),
                "RequestSelect plates carry report and credit icons"
            );
        }

        // 2) Snapshot update (e.g., credits/reports change) refreshes RequestSelect marks.
        core.update(|snapshot, core| {
            let mut tally = Tally::default();
            // Add 最上級レポート (id 13) so report n人分 updates.
            tally.take(13, crate::quantity::Count::Exact(2_000));
            snapshot.items = core.recognizer.rows(List::Items, &tally);
            snapshot.rework(&core.recognizer);
        });
        while rx.try_recv().is_ok() {}
        if cfg!(windows) {
            assert_ne!(
                core.overlay_marks(),
                initial_marks,
                "Snapshot update refreshes commission n人分 plates"
            );
        }

        // 3) Stage Select with Stage 14 visible emits 1 slanted urgent frame without GPUI repaint.
        let btn_14 = (1612.0, 884.0, 1772.0, 1001.0);
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Commission(Some(CommissionSeen {
                screen: CommissionScreen::StageSelect {
                    stage_14_enter: Some(btn_14),
                },
            }))),
        );
        assert!(
            rx.try_recv().is_err(),
            "StageSelect scroll/frame updates must NOT trigger GPUI window repaint"
        );
        if cfg!(windows) {
            assert_eq!(
                core.overlay_marks(),
                vec![
                    Mark::frame(btn_14, Shape::Slanted, Role::Urgent)
                        .with_anchor(crate::screen::Anchor::Top)
                ]
            );
        }

        // 4) Stage 14 scrolled out clears frame cleanly.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Commission(Some(CommissionSeen {
                screen: CommissionScreen::StageSelect {
                    stage_14_enter: None,
                },
            }))),
        );
        assert_eq!(core.overlay_marks(), Vec::new());
        assert!(
            rx.try_recv().is_err(),
            "scrolling Stage 14 off-screen must NOT trigger GPUI window repaint"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_commission_overlay_clears_on_gating_and_leave() {
        use crate::commission::CommissionScreen;

        let (core, dir, _rx) = shop_overlay_test_core("commission-gating", &Kept::default());
        let btn_14 = (1612.0, 884.0, 1772.0, 1001.0);
        let stage_14 = CommissionSeen {
            screen: CommissionScreen::StageSelect {
                stage_14_enter: Some(btn_14),
            },
        };

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Commission(Some(stage_14.clone()))),
        );
        core.set_overlay(false);
        assert_eq!(core.overlay_marks(), Vec::new(), "overlay OFF clears marks");
        core.set_overlay(true);
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1, "overlay ON restores mark");
        }
        core.set_paused(true);
        assert_eq!(core.overlay_marks(), Vec::new(), "pause clears marks");
        assert_eq!(core.live().commission, None, "pause clears live commission");
        core.set_paused(false);

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Commission(Some(stage_14))),
        );
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Place(None)));
        assert_eq!(core.overlay_marks(), Vec::new());
        assert_eq!(core.live().commission, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sample_mission_seen(area: u32, tab: crate::mission::MissionTab, dy: f32) -> MissionSeen {
        use crate::mission::VisibleStage;
        MissionSeen {
            area,
            tab,
            stages: [1, 2]
                .into_iter()
                .enumerate()
                .map(|(i, stage)| {
                    let y0 = 374.0 + i as f32 * 148.0 + dy;
                    VisibleStage {
                        area,
                        stage,
                        name: format!("{area}-{stage}"),
                        enter_button: (1596.0, y0, 1755.0, y0 + 95.0),
                    }
                })
                .collect(),
        }
    }

    fn seed_unmet_mission_farm(core: &Core) {
        use crate::work::{Farm, FarmStage};
        core.update(|snapshot, _| {
            snapshot.work.farm = Some(Farm {
                multiplier: 2,
                runs: 20,
                ap: 200,
                stages: ["26-1", "28-2", "29-1"]
                    .into_iter()
                    .map(|name| FarmStage {
                        name: name.to_owned(),
                        runs: 5,
                        ap: 50,
                        slots: vec!["帽子".to_owned()],
                    })
                    .collect(),
                next: Vec::new(),
            });
        });
    }

    #[test]
    fn core_mission_overlay_tracks_scroll_without_gpui_repaint_and_handles_tabs_and_gating() {
        use crate::{
            guide::{Direction, Mark, Role},
            mission::MissionTab,
            work::{Farm, NextStage},
        };

        let (core, dir, mut rx) = shop_overlay_test_core("mission", &Kept::default());
        seed_unmet_mission_farm(&core);
        while rx.try_recv().is_ok() {}

        // Enter Area 28 Normal (even with Place == None / no campaign active).
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Mission(Some(sample_mission_seen(
                28,
                MissionTab::Normal,
                0.0,
            )))),
        );
        assert!(
            rx.try_recv().is_err(),
            "Update::Mission must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            let marks = core.overlay_marks();
            assert_eq!(
                marks.len(),
                4,
                "28-2 frame + < arrow + > arrow + T10 equipment CountGrid"
            );
            assert!(matches!(
                (&marks[0], &marks[1], &marks[2], &marks[3]),
                (
                    Mark::Frame {
                        role: Role::Urgent,
                        rank: None,
                        ..
                    },
                    Mark::Arrow {
                        direction: Direction::Left,
                        ..
                    },
                    Mark::Arrow {
                        direction: Direction::Right,
                        ..
                    },
                    Mark::CountGrid { .. },
                )
            ));
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Scroll update shifts button rect without triggering GPUI repaint.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Mission(Some(sample_mission_seen(
                28,
                MissionTab::Normal,
                -42.0,
            )))),
        );
        assert!(
            rx.try_recv().is_err(),
            "Mission scroll update must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            assert!(matches!(
                core.overlay_marks()[0],
                Mark::Frame { area, .. } if (area.1 - 480.0).abs() < 0.1
            ));
        }

        // Place(None) (no campaign) must NOT clear active mission overlay.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Place(None)));
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 4);
        }

        // Snapshot update transitioning to golden ratio reached refreshes marks to Top 3 ranked.
        core.update(|snapshot, _| {
            snapshot.work.farm = Some(Farm {
                multiplier: 2,
                runs: 0,
                ap: 0,
                stages: Vec::new(),
                next: ["28-1", "28-2"]
                    .into_iter()
                    .map(|name| NextStage {
                        name: name.to_owned(),
                        slots: vec!["帽子".to_owned()],
                    })
                    .collect(),
            });
        });
        if cfg!(windows) {
            let marks = core.overlay_marks();
            assert_eq!(
                marks.len(),
                3,
                "Top 2 visible in Area 28 + T10 equipment CountGrid, no arrows"
            );
            assert!(matches!(marks[0], Mark::Frame { rank: Some(1), .. }));
            assert!(matches!(marks[1], Mark::Frame { rank: Some(2), .. }));
            assert!(matches!(marks[2], Mark::CountGrid { .. }));
        }

        core.apply_watch_update(&Status::OtherScreen, Some(Update::Mission(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_mission_hard_tab_keeps_equipment_grid_and_reserved_hard_grid() {
        use crate::{guide::Mark, mission::MissionTab};

        let (core, dir, mut rx) = shop_overlay_test_core("mission-hard", &Kept::default());
        seed_unmet_mission_farm(&core);
        core.update(|snapshot, _| {
            snapshot.hard.push(crate::work::HardCard {
                id: 10000,
                name: "アルの神名文字".to_owned(),
                icon: "item_icon_secretstone_aru".to_owned(),
                stages: vec!["18-3".to_owned()],
                ap: 60,
                star: Some(6),
                held: Some(crate::quantity::Count::Exact(148)),
                done: false,
                reserved: true,
            });
        });
        while rx.try_recv().is_ok() {}

        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Mission(Some(sample_mission_seen(
                28,
                MissionTab::Hard,
                0.0,
            )))),
        );
        assert!(
            rx.try_recv().is_err(),
            "Hard tab Update::Mission must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            let marks = core.overlay_marks();
            assert_eq!(marks.len(), 2, "Hard tab keeps CountGrid + StudentGrid");
            assert!(matches!(marks[0], Mark::CountGrid { .. }));
            assert!(matches!(marks[1], Mark::StudentGrid { .. }));
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        core.apply_watch_update(&Status::OtherScreen, Some(Update::Mission(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_bounty_overlay_updates_without_gpui_repaint_and_clears_on_stage_select_and_leave() {
        use crate::bounty::{self, BountySeen, LocationCard};
        use crate::guide::Mark;

        let (core, dir, mut rx) = shop_overlay_test_core("bounty", &Kept::default());
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(bounty::TITLE)))),
        );
        while rx.try_recv().is_ok() {}

        let seen_top = BountySeen {
            cards: vec![
                LocationCard {
                    index: 0,
                    name: "ハイウェイ",
                    area: (983.5, 233.0, 1860.5, 404.5),
                    title_left_x: 1608.0,
                },
                LocationCard {
                    index: 1,
                    name: "砂漠の線路",
                    area: (983.5, 417.0, 1860.5, 588.5),
                    title_left_x: 1609.0,
                },
            ],
        };
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Bounty(Some(seen_top))));
        assert!(
            rx.try_recv().is_err(),
            "Bounty scroll update must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            let marks = core.overlay_marks();
            assert_eq!(marks.len(), 2, "2 visible full cards emit 2 StockTables");
            assert!(marks.iter().all(|m| matches!(m, Mark::StockTable { .. })));
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Entering Bounty Stage Select emits Update::Bounty(None) while Place stays 指名手配 -> clears overlay.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Bounty(None)));
        assert_eq!(
            core.overlay_marks(),
            Vec::new(),
            "Stage Select clears marks"
        );

        // Re-entering Location Select then leaving to another screen clears live.bounty and marks.
        core.set_bounty_seen(Some(BountySeen {
            cards: vec![LocationCard {
                index: 4,
                name: "屋敷",
                area: (983.5, 846.0, 1860.5, 1018.0),
                title_left_x: 1735.0,
            }],
        }));
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1);
        }
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen("学園交流会")))),
        );
        assert_eq!(
            core.live().bounty,
            None,
            "leaving 指名手配 clears live.bounty"
        );
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_schedule_overlay_updates_without_gpui_repaint_and_survives_snapshot_updates() {
        use crate::guide::Mark;
        use crate::schedule::{self, ScheduleCard, ScheduleSeen};

        let (core, dir, mut rx) = shop_overlay_test_core("schedule", &Kept::default());
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(schedule::TITLE)))),
        );
        while rx.try_recv().is_ok() {}

        let seen = ScheduleSeen {
            cards: vec![
                ScheduleCard {
                    index: 0,
                    name: "シャーレオフィス",
                    school: None,
                    area: (978.0, 209.0, 1850.0, 357.0),
                },
                ScheduleCard {
                    index: 2,
                    name: "ゲヘナ学園・中央区",
                    school: Some("ゲヘナ"),
                    area: (978.0, 526.0, 1850.0, 674.5),
                },
                ScheduleCard {
                    index: 3,
                    name: "アビドス高等学校",
                    school: Some("アビドス"),
                    area: (978.0, 685.0, 1850.0, 833.5),
                },
            ],
        };
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Schedule(Some(seen))));
        assert!(
            rx.try_recv().is_err(),
            "Schedule scroll update must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            let marks = core.overlay_marks();
            assert_eq!(marks.len(), 2, "only the 2 school cards emit StockTables");
            assert!(marks.iter().all(|m| matches!(
                m,
                Mark::StockTable {
                    tier_start: 1,
                    rows,
                    ..
                } if rows.len() == 2
            )));
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Snapshot updates (such as periodic credit reads) must preserve active schedule overlays.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Credits(123_456)));
        assert!(
            core.live().schedule.is_some(),
            "periodic credits snapshot update must NOT wipe live.schedule"
        );
        if cfg!(windows) {
            assert_eq!(
                core.overlay_marks().len(),
                2,
                "schedule StockTables remain active after credit snapshot update"
            );
        }

        // Pausing must clear live.schedule so resuming does not flash stale marks.
        core.set_paused(true);
        assert_eq!(
            core.live().schedule,
            None,
            "pausing must clear live.schedule"
        );
        core.set_paused(false);
        assert_eq!(
            core.overlay_marks(),
            Vec::new(),
            "resuming after pause must not flash stale schedule marks"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_schedule_overlay_clears_on_chosen_screen_and_modal() {
        use crate::schedule::{self, ScheduleCard, ScheduleSeen};

        let (core, dir, _) = shop_overlay_test_core("schedule-clear", &Kept::default());
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(schedule::TITLE)))),
        );
        core.set_schedule_seen(Some(ScheduleSeen {
            cards: vec![ScheduleCard {
                index: 2,
                name: "ゲヘナ学園・中央区",
                school: Some("ゲヘナ"),
                area: (978.0, 526.0, 1850.0, 674.5),
            }],
        }));
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1);
        }

        // Entering スケジュールを選択 transitions Place to Place::Schedule -> clears overlay.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("ゲヘナ"))))),
        );
        assert_eq!(
            core.live().schedule,
            None,
            "entering スケジュールを選択 clears live.schedule"
        );
        assert_eq!(core.overlay_marks(), Vec::new());

        // Returning to Location Select then clearing via Update::Schedule(None) (e.g. ticket modal).
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(schedule::TITLE)))),
        );
        core.set_schedule_seen(Some(ScheduleSeen {
            cards: vec![ScheduleCard {
                index: 5,
                name: "トリニティ・スクエア",
                school: Some("トリニティ"),
                area: (978.0, 368.0, 1850.0, 516.5),
            }],
        }));
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1);
        }
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Schedule(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_schedule_rooms_overlay_tracks_dialog_preserves_credits_and_clears_cleanly() {
        use crate::schedule::{self, ScheduleRoomsSeen};

        let (core, dir, mut rx) = shop_overlay_test_core("schedule-rooms", &Kept::default());
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("ゲヘナ"))))),
        );
        while rx.try_recv().is_ok() {}

        let seen = ScheduleRoomsSeen {
            location_index: 2,
            location: "ゲヘナ学園・中央区",
            school: Some("ゲヘナ"),
            slots: [true; 8],
        };
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::ScheduleRooms(Some(seen.clone()))),
        );
        assert!(
            rx.try_recv().is_err(),
            "ScheduleRooms update must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            assert_eq!(
                core.overlay_marks().len(),
                10,
                "8-card Gehenna dialog emits 5 rarity frames + 5 single-tier StockTables"
            );
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Periodic credit snapshot update must preserve live.schedule_rooms.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Credits(987_654)));
        assert!(core.live().schedule_rooms.is_some());
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 10);
        }

        // Closing the dialog back to スケジュールを選択 clears marks via Update::ScheduleRooms(None).
        core.apply_watch_update(&Status::OtherScreen, Some(Update::ScheduleRooms(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        // Switching to another school's Place::Schedule clears stale rooms immediately.
        core.set_schedule_rooms_seen(Some(seen.clone()));
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("アビドス"))))),
        );
        assert_eq!(core.live().schedule_rooms, None);
        assert_eq!(core.overlay_marks(), Vec::new());

        // Leaving Place::Schedule for another screen clears live.schedule_rooms via retain_overlays_for.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("ゲヘナ"))))),
        );
        core.set_schedule_rooms_seen(Some(seen.clone()));
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(schedule::TITLE)))),
        );
        assert_eq!(core.live().schedule_rooms, None);
        assert_eq!(core.overlay_marks(), Vec::new());

        // Pausing clears live.schedule_rooms so resuming never flashes stale marks.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("ゲヘナ"))))),
        );
        core.set_schedule_rooms_seen(Some(seen));
        core.set_paused(true);
        assert_eq!(core.live().schedule_rooms, None);
        core.set_paused(false);
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_schedule_chosen_overlay_tracks_location_preserves_credits_and_clears_cleanly() {
        use crate::schedule::{self, ScheduleChosenSeen};

        let (core, dir, mut rx) = shop_overlay_test_core("schedule-chosen", &Kept::default());
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("アビドス"))))),
        );
        while rx.try_recv().is_ok() {}

        let seen = ScheduleChosenSeen {
            location_index: 3,
            location: "アビドス高等学校",
            school: Some("アビドス"),
        };
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::ScheduleChosen(Some(seen.clone()))),
        );
        assert!(
            rx.try_recv().is_err(),
            "ScheduleChosen update must NOT trigger GPUI window repaints"
        );
        if cfg!(windows) {
            assert_eq!(
                core.overlay_marks().len(),
                1,
                "chosen school screen emits one 4-tier StockTable left of the All Schedules button"
            );
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Periodic credit snapshot update must preserve live.schedule_chosen.
        core.apply_watch_update(&Status::OtherScreen, Some(Update::Credits(123_456)));
        assert!(core.live().schedule_chosen.is_some());
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1);
        }

        // Opening a modal or leaving clears marks via Update::ScheduleChosen(None).
        core.apply_watch_update(&Status::OtherScreen, Some(Update::ScheduleChosen(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        // Switching to another school's Place::Schedule clears stale chosen state immediately.
        core.set_schedule_chosen_seen(Some(seen.clone()));
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("ゲヘナ"))))),
        );
        assert_eq!(core.live().schedule_chosen, None);
        assert_eq!(core.overlay_marks(), Vec::new());

        // Returning to Location Select clears live.schedule_chosen via retain_overlays_for.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("アビドス"))))),
        );
        core.set_schedule_chosen_seen(Some(seen.clone()));
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(schedule::TITLE)))),
        );
        assert_eq!(core.live().schedule_chosen, None);
        assert_eq!(core.overlay_marks(), Vec::new());

        // Pausing clears live.schedule_chosen so resuming never flashes stale marks.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Schedule(Some("アビドス"))))),
        );
        core.set_schedule_chosen_seen(Some(seen));
        core.set_paused(true);
        assert_eq!(core.live().schedule_chosen, None);
        core.set_paused(false);
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn core_list_progress_overlay_updates_without_gpui_repaint_survives_place_none_and_clears_cleanly()
     {
        use crate::watch::{ListProgress, Screen};

        let (core, dir, mut rx) = shop_overlay_test_core("list-progress", &Kept::default());
        while rx.try_recv().is_ok() {}

        let reading_items = Status::Reading {
            list: Screen::Items,
            fps: 29.9,
            dropped: 0,
        };
        let progress = ListProgress {
            list: List::Items,
            read: 25,
            updated: 3,
        };
        core.apply_watch_update(&reading_items, Some(Update::ListProgress(Some(progress))));
        assert!(
            rx.try_recv().is_err(),
            "ListProgress overlay update must NOT trigger GPUI window repaints"
        );
        assert_eq!(core.live().list_progress, Some(progress));
        if cfg!(windows) {
            assert_eq!(core.overlay_marks().len(), 1);
        } else {
            assert_eq!(core.overlay_marks(), Vec::new());
        }

        // Settling Steady<Place> to Place(None) on frame 3 must NOT wipe active list_progress.
        core.apply_watch_update(&reading_items, Some(Update::Place(None)));
        assert_eq!(core.live().list_progress, Some(progress));

        // Data updates (List / Credits) preserve live.list_progress.
        core.apply_watch_update(&reading_items, Some(Update::Credits(500_000)));
        assert_eq!(core.live().list_progress, Some(progress));

        // Entering a named Place screen clears live.list_progress via retain_overlays_for.
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(
                crate::guide::NORMAL_SHOP_SCREEN,
            )))),
        );
        assert_eq!(core.live().list_progress, None);

        // Pausing clears live.list_progress immediately.
        core.set_list_progress(Some(progress));
        core.set_paused(true);
        assert_eq!(core.live().list_progress, None);
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_progress_overlay_paints_above_hoyusu_without_overlapping_hoyusu_or_list_panel() {
        use crate::watch::{ListProgress, Screen};

        if !cfg!(windows) {
            return;
        }
        let (core, dir, _) = shop_overlay_test_core("list-progress-d2d", &Kept::default());
        let reading_items = Status::Reading {
            list: Screen::Items,
            fps: 29.9,
            dropped: 0,
        };
        let live = core.live_state();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let cases = [
            (
                "items-16x9-list-top.png",
                ListProgress {
                    list: List::Items,
                    read: 185,
                    updated: 12,
                },
                (560.0, 640.0, 900.0, 704.0),
                (729.0, 718.0, 864.0, 819.0),
                1035.0,
            ),
            (
                "items-4x3-ooparts.png",
                ListProgress {
                    list: List::Items,
                    read: 20,
                    updated: 0,
                },
                (560.0, 640.0, 900.0, 704.0),
                (728.0, 719.0, 864.0, 819.0),
                1035.0,
            ),
            (
                "equipment-16x9-top.png",
                ListProgress {
                    list: List::Equipment,
                    read: 248,
                    updated: 7,
                },
                (620.0, 760.0, 968.0, 825.0),
                (799.0, 846.0, 934.0, 945.0),
                999.0,
            ),
        ];
        for (fixture, prog, above_box, hoyusu_box, panel_left_ref) in cases {
            let base = image::open(root.join(fixture))
                .expect("fixture opens")
                .to_rgb8();
            live.note_source_found(
                crate::live::CaptureSource::Window,
                Some((0, 0)),
                Some(base.dimensions()),
                true,
            );
            core.apply_watch_update(&reading_items, Some(Update::ListProgress(Some(prog))));
            let composed = live.composite_overlay(base.clone(), &live.snapshot());
            assert!(composed.overlay_active);
            let vp = crate::guide::Viewport::new(base.width(), base.height()).expect("viewport");
            let anc = crate::screen::Anchor::Bottom;
            let (ax0, ay0, ax1, ay1) = vp.area(above_box, anc);
            let (hx0, hy0, hx1, hy1) = vp.area(hoyusu_box, anc);
            let (panel_px, _) = vp.point((panel_left_ref, 540.0), crate::screen::Anchor::Top);

            let changed_above = ((ay0 as u32)..(ay1 as u32).min(base.height()))
                .flat_map(|y| ((ax0 as u32)..(ax1 as u32).min(base.width())).map(move |x| (x, y)))
                .filter(|&(x, y)| composed.image.get_pixel(x, y) != base.get_pixel(x, y))
                .count();
            assert!(changed_above > 500, "{fixture}: got {changed_above}");

            for y in (hy0 as u32 + 2)..(hy1 as u32).min(base.height()) {
                for x in (hx0 as u32)..(hx1 as u32).min(base.width()) {
                    assert_eq!(composed.image.get_pixel(x, y), base.get_pixel(x, y));
                }
            }
            for y in 0..base.height() {
                for x in (panel_px.ceil() as u32)..base.width() {
                    assert_eq!(composed.image.get_pixel(x, y), base.get_pixel(x, y));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn load_kakera_fixture(rel: &str) -> (image::RgbImage, crate::shop::Seen) {
        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(rel);
        let raw = image::open(&fixture)
            .expect("kakera fixture loads")
            .to_rgb8();
        let norm = crate::screen::normalize(&raw).into_owned();
        let seen = recognizer
            .read_shop(&norm)
            .expect("recognizer reads kakera shop fixture");
        assert_eq!(seen.shop, "カケラ(文字)");
        (raw, seen)
    }

    fn maybe_dump_kakera_png(img: &image::RgbImage, name: &str) {
        if let Some(dir) = std::env::var_os("AOI_DUMP_KAKERA_PNG_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            img.save(dir.join(name)).expect("kakera PNG saves");
        }
    }

    fn sample_kakera_kept(cards: &[crate::shop::VisibleCard]) -> Kept {
        use crate::{
            quantity::Count,
            student::{Training, Weapon},
        };

        let make_training = |rarity: u8, weapon_stars: Option<u8>| Training {
            level: Some(90),
            rarity: Some(rarity),
            bond: Some(20),
            skills: [Some(5), Some(10), Some(10), Some(10)],
            weapon: Some(weapon_stars.map(|stars| Weapon { level: 50, stars })),
            equipment: [None, None, None],
            gear: Some(0),
            ability: [Some(0), Some(0), Some(0)],
        };
        let mut kept = Kept::default();
        kept.students.insert(cards[0].id, make_training(3, None));
        kept.students.insert(cards[1].id, make_training(4, None));
        kept.students.insert(cards[2].id, make_training(5, Some(1)));
        kept.students.insert(cards[3].id, make_training(5, Some(2)));
        kept.students.insert(cards[4].id, make_training(5, Some(3)));
        kept.students.insert(cards[5].id, make_training(5, Some(4)));
        // cards[6]: ★5 with unread weapon -> Unknown; cards[7]: unread student -> Unknown.
        kept.students.insert(
            cards[6].id,
            Training {
                weapon: None,
                ..make_training(5, None)
            },
        );
        for (idx, count) in [0, 42, 148, 1_234, 95, 320, 15].into_iter().enumerate() {
            kept.items.insert(cards[idx].id, Count::Exact(count));
        }
        // cards[7]: unread item count -> "?".
        kept
    }

    #[test]
    fn core_kakera_shop_overlay_emits_badges_tracks_scroll_and_updates_on_purchase() {
        use crate::{
            guide::{Mark, StarBadge},
            quantity::Count,
            watch::Screen,
        };

        let (_, seen) = load_kakera_fixture("shops/kakera-2.png");
        assert_eq!(seen.cards.len(), 8, "kakera-2 fixture has 8 visible cards");

        let kept = sample_kakera_kept(&seen.cards);
        let (core, dir, mut rx) = shop_overlay_test_core("kakera-badges", &kept);
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 30.0,
            dropped: 0,
        };
        core.apply_watch_update(
            &active_shop,
            Some(Update::Place(Some(Place::Shop("カケラ(文字)")))),
        );
        while rx.try_recv().is_ok() {}
        assert_eq!(
            core.overlay_marks(),
            Vec::new(),
            "no badges before ShopView arrives"
        );

        core.apply_watch_update(
            &active_shop,
            Some(Update::ShopView(ShopView {
                shop: "カケラ(文字)",
                cards: seen.cards.clone(),
            })),
        );
        assert!(
            rx.try_recv().is_err(),
            "Update::ShopView must NOT trigger GPUI window repaint"
        );
        let marks = core.overlay_marks();
        let expected_len = if cfg!(windows) { 8 } else { 0 };
        assert_eq!(marks.len(), expected_len);

        if cfg!(windows) {
            let expected = [
                (StarBadge::Student(3), "0", false, false),
                (StarBadge::Student(4), "42", false, false),
                (StarBadge::Weapon(1), "148", false, false),
                (StarBadge::Weapon(2), "1,234", false, false),
                (StarBadge::Weapon(3), "95", false, false),
                (StarBadge::Weapon(4), "320", false, true),
                (StarBadge::Unknown, "15", false, false),
                (StarBadge::Unknown, "?", true, false),
            ];
            for (mark, exp) in marks.iter().zip(expected) {
                let Mark::ElephBadge {
                    star,
                    count,
                    count_unread,
                    done,
                    ..
                } = mark
                else {
                    panic!("expected Mark::ElephBadge, got {mark:?}");
                };
                assert_eq!((*star, count.as_str(), *count_unread, *done), exp);
            }

            let mut scrolled = seen.cards.clone();
            for c in &mut scrolled {
                c.icon_area.1 -= 30.0;
                c.icon_area.3 -= 30.0;
            }
            let Mark::ElephBadge { at: before_at, .. } = marks[0] else {
                unreachable!()
            };
            core.apply_watch_update(
                &active_shop,
                Some(Update::ShopView(ShopView {
                    shop: "カケラ(文字)",
                    cards: scrolled,
                })),
            );
            assert!(rx.try_recv().is_err(), "scroll ShopView skips GPUI repaint");
            let Mark::ElephBadge { at: after_at, .. } = core.overlay_marks()[0] else {
                unreachable!()
            };
            assert!((after_at.1 - (before_at.1 - 30.0)).abs() < 0.01);

            core.update(|snapshot, core| {
                let mut tally =
                    Tally::seeded(snapshot.items.iter().map(|r| (r.id, r.count)).collect());
                tally.take(seen.cards[0].id, Count::Exact(20));
                snapshot.items = core.recognizer.rows(List::Items, &tally);
                snapshot.rework(&core.recognizer);
            });
            let Mark::ElephBadge { count, .. } = &core.overlay_marks()[0] else {
                unreachable!()
            };
            assert_eq!(count, "20", "purchase immediately refreshes badge count");
        }

        core.apply_watch_update(&Status::OtherScreen, Some(Update::Place(None)));
        assert_eq!(core.overlay_marks(), Vec::new());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn assert_kakera_frame_badges(
        label: &str,
        base: &image::RgbImage,
        composed: &image::RgbImage,
        cards: &[crate::shop::VisibleCard],
    ) {
        let vp = crate::guide::Viewport::new(base.width(), base.height()).expect("viewport");
        for card in cards {
            let (ix0, iy0, ix1, iy1) = vp.area(card.icon_area, crate::screen::Anchor::Top);
            let (bx0, _by0, bx1, by1) = vp.area(card.buy_area, crate::screen::Anchor::Top);
            let band_top = (iy0 - 22.0 * vp.scale).max(0.0) as u32;
            let band_bot = (iy0 + 14.0 * vp.scale).min(base.height() as f32) as u32;
            let changed_badge = (band_top..band_bot)
                .flat_map(|y| ((ix0 as u32)..(ix1 as u32).min(base.width())).map(move |x| (x, y)))
                .filter(|&(x, y)| composed.get_pixel(x, y) != base.get_pixel(x, y))
                .count();
            assert!(
                changed_badge > 300,
                "{label}: card {} must draw visible badge above icon, got {changed_badge}",
                card.id
            );

            // Must never touch the lower icon (face center / x1 / bar) or buy button.
            let lower_start = (iy0 + 20.0 * vp.scale).min(iy1) as u32;
            let bar_and_buy_end = (by1 as u32).min(base.height());
            for y in lower_start..bar_and_buy_end {
                for x in (bx0 as u32)..(bx1 as u32).min(base.width()) {
                    assert_eq!(
                        composed.get_pixel(x, y),
                        base.get_pixel(x, y),
                        "{label}: card {} leaked into lower icon/bar/buy area at ({x}, {y})",
                        card.id
                    );
                }
            }
        }
    }

    #[test]
    fn kakera_shop_overlay_paints_above_icons_without_overlapping_titles_bars_or_buttons() {
        use crate::{live::CaptureSource, watch::Screen};
        use image::{Rgb, RgbImage, imageops::FilterType};

        if !cfg!(windows) {
            return;
        }
        let (raw_16x9, seen_16x9) = load_kakera_fixture("shops/kakera-2.png");
        assert_eq!(seen_16x9.cards.len(), 8);

        let scaled_1280 = image::imageops::resize(&raw_16x9, 1280, 720, FilterType::Triangle);
        let mut frame_4x3 = RgbImage::from_pixel(1280, 960, Rgb([0, 0, 0]));
        image::imageops::overlay(&mut frame_4x3, &scaled_1280, 0, 0);
        let recognizer = Recognizer::embedded().expect("embedded data loads");
        let seen_4x3 = recognizer
            .read_shop(&frame_4x3)
            .expect("recognizer reads 4:3 1280x960 kakera frame");
        assert_eq!(seen_4x3.shop, "カケラ(文字)");
        assert_eq!(seen_4x3.cards.len(), 8);

        let kept = sample_kakera_kept(&seen_16x9.cards);
        let (core, dir, _) = shop_overlay_test_core("kakera-d2d", &kept);
        let live = core.live_state();
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 30.0,
            dropped: 0,
        };
        core.apply_watch_update(
            &active_shop,
            Some(Update::Place(Some(Place::Shop("カケラ(文字)")))),
        );

        for (label, base, seen) in [
            ("kakera_16x9_2222x1250.png", &raw_16x9, &seen_16x9),
            ("kakera_4x3_1280x960.png", &frame_4x3, &seen_4x3),
        ] {
            live.note_source_found(
                CaptureSource::Window,
                Some((0, 0)),
                Some(base.dimensions()),
                true,
            );
            core.apply_watch_update(
                &active_shop,
                Some(Update::ShopView(ShopView {
                    shop: "カケラ(文字)",
                    cards: seen.cards.clone(),
                })),
            );
            let composed = live.composite_overlay(base.clone(), &live.snapshot());
            assert!(composed.overlay_active, "{label}: overlay must be active");
            maybe_dump_kakera_png(&composed.image, label);
            assert_kakera_frame_badges(label, base, &composed.image, &seen.cards);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn maybe_dump_shop_eleph_png(img: &image::RgbImage, name: &str) {
        if let Some(dir) = std::env::var_os("AOI_DUMP_SHOP_ELEPH_PNG_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            img.save(dir.join(name)).expect("shop eleph PNG saves");
        }
    }

    fn sample_training(rarity: u8, weapon_stars: Option<u8>) -> crate::student::Training {
        use crate::student::{Training, Weapon};
        Training {
            level: Some(90),
            rarity: Some(rarity),
            bond: Some(20),
            skills: [Some(5), Some(10), Some(10), Some(10)],
            weapon: Some(weapon_stars.map(|stars| Weapon { level: 50, stars })),
            equipment: [None, None, None],
            gear: Some(0),
            ability: [Some(0), Some(0), Some(0)],
        }
    }

    fn letterbox_4x3(raw: &image::RgbImage) -> image::RgbImage {
        use image::{Rgb, RgbImage, imageops::FilterType};
        let scaled = image::imageops::resize(raw, 1280, 720, FilterType::Triangle);
        let mut frame = RgbImage::from_pixel(1280, 960, Rgb([0, 0, 0]));
        image::imageops::overlay(&mut frame, &scaled, 0, 0);
        frame
    }

    fn changed_pixels_in_badge_band(
        base: &image::RgbImage,
        composed: &image::RgbImage,
        card: &crate::shop::VisibleCard,
    ) -> usize {
        let vp = crate::guide::Viewport::new(base.width(), base.height()).unwrap();
        let (ix0, iy0, ix1, _) = vp.area(card.icon_area, crate::screen::Anchor::Top);
        let band_top = (iy0 - 22.0 * vp.scale).max(0.0) as u32;
        let band_bot = (iy0 + 14.0 * vp.scale).min(base.height() as f32) as u32;
        (band_top..band_bot)
            .flat_map(|y| ((ix0 as u32)..(ix1 as u32).min(base.width())).map(move |x| (x, y)))
            .filter(|&(x, y)| composed.get_pixel(x, y) != base.get_pixel(x, y))
            .count()
    }

    #[test]
    fn jukutatsu_overlay_coexists_with_reservations_and_eleph_badges() {
        use crate::{live::CaptureSource, shop::Shelf, strategy::Reserve, watch::Screen};

        if !cfg!(windows) {
            return;
        }
        let rec = Recognizer::embedded().expect("embedded data loads");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let raw_juku = image::open(fixtures.join("shops/jukutatsu.png"))
            .unwrap()
            .to_rgb8();
        let seen_juku = rec
            .read_shop(&crate::screen::normalize(&raw_juku))
            .expect("jukutatsu reads");
        let juku_4x3 = letterbox_4x3(&raw_juku);
        let seen_juku_4x3 = rec.read_shop(&juku_4x3).expect("jukutatsu 4:3 reads");
        assert_eq!((seen_juku.cards.len(), seen_juku_4x3.cards.len()), (8, 8));

        let mut kept_juku = sample_kakera_kept(&seen_juku.cards);
        kept_juku.shops.insert(
            "熟達証書".to_owned(),
            Shelf {
                read_at: "2026-12-30 14:00:00".to_owned(),
                offers: seen_juku.offers.clone(),
                held: seen_juku.held.clone(),
            },
        );
        for card in seen_juku.cards.iter().take(2) {
            kept_juku.reserved.insert(Reserve {
                shop: "熟達証書".to_owned(),
                id: card.id,
                coin: card.coin.clone(),
            });
        }
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 30.0,
            dropped: 0,
        };
        let (core, dir, _) = shop_overlay_test_core("juku-coexist", &kept_juku);
        let live = core.live_state();
        core.apply_watch_update(
            &active_shop,
            Some(Update::Place(Some(Place::Shop("熟達証書")))),
        );
        for (label, base, seen) in [
            ("jukutatsu_16x9.png", &raw_juku, &seen_juku),
            ("jukutatsu_4x3.png", &juku_4x3, &seen_juku_4x3),
        ] {
            live.note_source_found(
                CaptureSource::Window,
                Some((0, 0)),
                Some(base.dimensions()),
                true,
            );
            core.apply_watch_update(
                &active_shop,
                Some(Update::ShopView(ShopView {
                    shop: "熟達証書",
                    cards: seen.cards.clone(),
                })),
            );
            assert_eq!(core.overlay_marks().len(), 1 + 2 + 8, "{label}");
            let composed = live.composite_overlay(base.clone(), &live.snapshot());
            assert!(composed.overlay_active, "{label}: overlay active");
            maybe_dump_shop_eleph_png(&composed.image, label);

            let vp = crate::guide::Viewport::new(base.width(), base.height()).unwrap();
            for card in &seen.cards {
                assert!(
                    changed_pixels_in_badge_band(base, &composed.image, card) > 300,
                    "{label}: card {} badge painted",
                    card.id
                );
                let (ix0, iy0, ix1, iy1) = vp.area(card.icon_area, crate::screen::Anchor::Top);
                let lower_start = (iy0 + 20.0 * vp.scale).min(iy1) as u32;
                let lower_end = (iy1 as u32).min(base.height());
                for y in lower_start..lower_end {
                    for x in (ix0 as u32 + 12)..(ix1 as u32).saturating_sub(12).min(base.width()) {
                        assert_eq!(
                            composed.image.get_pixel(x, y),
                            base.get_pixel(x, y),
                            "{label}: card {} leaked into icon face at ({x}, {y})",
                            card.id
                        );
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_month_end_shops_paint_badges_only_on_elephs() {
        use crate::{
            live::CaptureSource, quantity::Count, shop::Shelf, strategy::Reserve, watch::Screen,
        };

        if !cfg!(windows) {
            return;
        }
        let rec = Recognizer::embedded().expect("embedded data loads");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let active_shop = Status::Reading {
            list: Screen::Shops,
            fps: 30.0,
            dropped: 0,
        };
        for (rel, shop_name, dump_name) in [
            (
                "shops/souryokusen-end.png",
                "総力戦",
                "souryokusen_end_16x9.png",
            ),
            (
                "shops/jukutatsu-end.png",
                "熟達証書",
                "jukutatsu_end_16x9.png",
            ),
            (
                "shops/shimeitehai-2.png",
                "指名手配",
                "shimeitehai2_16x9.png",
            ),
        ] {
            let raw = image::open(fixtures.join(rel)).unwrap().to_rgb8();
            let seen = rec
                .read_shop(&crate::screen::normalize(&raw))
                .expect("mixed shop reads");
            let mut kept = Kept::default();
            kept.shops.insert(
                shop_name.to_owned(),
                Shelf {
                    read_at: "2026-12-30 14:00:00".to_owned(),
                    offers: seen.offers.clone(),
                    held: seen.held.clone(),
                },
            );
            for (i, c) in seen.cards.iter().filter(|c| c.eleph).enumerate() {
                kept.students
                    .insert(c.id, sample_training(5, Some(((i % 4) + 1) as u8)));
                kept.items.insert(c.id, Count::Exact(45 * (i as u32 + 1)));
            }
            kept.reserved.insert(Reserve {
                shop: shop_name.to_owned(),
                id: seen.cards[0].id,
                coin: seen.cards[0].coin.clone(),
            });
            let (core, dir, _) = shop_overlay_test_core(shop_name, &kept);
            let live = core.live_state();
            live.note_source_found(
                CaptureSource::Window,
                Some((0, 0)),
                Some(raw.dimensions()),
                true,
            );
            core.apply_watch_update(
                &active_shop,
                Some(Update::Place(Some(Place::Shop(shop_name)))),
            );
            core.apply_watch_update(
                &active_shop,
                Some(Update::ShopView(ShopView {
                    shop: shop_name,
                    cards: seen.cards.clone(),
                })),
            );
            let composed = live.composite_overlay(raw.clone(), &live.snapshot());
            assert!(composed.overlay_active, "{rel}: overlay active");
            maybe_dump_shop_eleph_png(&composed.image, dump_name);

            for card in &seen.cards {
                let changed = changed_pixels_in_badge_band(&raw, &composed.image, card);
                if card.eleph {
                    assert!(changed > 300, "{rel}: eleph card {} gets badge", card.id);
                } else {
                    assert_eq!(
                        changed, 0,
                        "{rel}: non-eleph card {} must receive ZERO badge pixels",
                        card.id
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn arena_shop_overlay_paints_eleph_badges_clear_of_checkbox_and_non_elephs() {
        use crate::{live::CaptureSource, quantity::Count, shop::ARENA_SCREEN};

        if !cfg!(windows) {
            return;
        }
        let rec = Recognizer::embedded().expect("embedded data loads");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let raw_arena = image::open(fixtures.join("titles/shop-senjutsu.png"))
            .unwrap()
            .to_rgb8();
        let cards_16x9 = rec
            .read_arena_shop(&crate::screen::normalize(&raw_arena))
            .expect("arena 16:9 reads");
        let arena_4x3 = letterbox_4x3(&raw_arena);
        let cards_4x3 = rec.read_arena_shop(&arena_4x3).expect("arena 4:3 reads");
        let elephs: Vec<_> = cards_16x9.iter().filter(|c| c.eleph).collect();
        assert_eq!(elephs.len(), 2);

        let mut kept = Kept::default();
        kept.students
            .insert(elephs[0].id, sample_training(5, Some(2)));
        kept.items.insert(elephs[0].id, Count::Exact(1_234));
        kept.students
            .insert(elephs[1].id, sample_training(5, Some(4)));
        kept.items.insert(elephs[1].id, Count::Exact(42));
        let (core, dir, _) = shop_overlay_test_core("arena-d2d", &kept);
        let live = core.live_state();
        core.apply_watch_update(
            &Status::OtherScreen,
            Some(Update::Place(Some(Place::Screen(ARENA_SCREEN)))),
        );
        for (label, base, cards) in [
            ("senjutsu_16x9.png", &raw_arena, &cards_16x9),
            ("senjutsu_4x3.png", &arena_4x3, &cards_4x3),
        ] {
            live.note_source_found(
                CaptureSource::Window,
                Some((0, 0)),
                Some(base.dimensions()),
                true,
            );
            core.apply_watch_update(
                &Status::OtherScreen,
                Some(Update::ShopView(ShopView {
                    shop: ARENA_SCREEN,
                    cards: cards.clone(),
                })),
            );
            assert_eq!(core.overlay_marks().len(), 2, "{label}: 2 eleph badges");
            let composed = live.composite_overlay(base.clone(), &live.snapshot());
            assert!(composed.overlay_active, "{label}: overlay active");
            maybe_dump_shop_eleph_png(&composed.image, label);

            let vp = crate::guide::Viewport::new(base.width(), base.height()).unwrap();
            for card in cards {
                let changed = changed_pixels_in_badge_band(base, &composed.image, card);
                if card.eleph {
                    assert!(changed > 300, "{label}: eleph card {} gets badge", card.id);
                    let (ix0, iy0, _, iy1) = vp.area(card.icon_area, crate::screen::Anchor::Top);
                    let check_left = (ix0 + 10.0 * vp.scale) as u32;
                    let check_right = (ix0 + 50.0 * vp.scale) as u32;
                    let check_top = (iy0 - 15.0 * vp.scale).max(0.0) as u32;
                    let check_bottom = (iy0 + 40.0 * vp.scale).min(iy1) as u32;
                    for y in check_top..check_bottom {
                        for x in check_left..check_right {
                            assert_eq!(
                                composed.image.get_pixel(x, y),
                                base.get_pixel(x, y),
                                "{label}: card {} badge touched top-left checkbox at ({x}, {y})",
                                card.id
                            );
                        }
                    }
                } else {
                    assert_eq!(
                        changed, 0,
                        "{label}: non-eleph card {} must receive ZERO badge pixels",
                        card.id
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
