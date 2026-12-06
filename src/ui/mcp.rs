//! Bridge and MCP tool provider connecting the local HTTP MCP server to the running GPUI
//! `Aoi` window entity.
//!
//! HTTP requests execute on worker threads and dispatch typed `UiCommand`s over an
//! event-driven `futures::channel::mpsc` channel to a `window.spawn` task on the GPUI UI
//! thread. There is zero idle polling and zero memory overhead when no MCP requests arrive.
//! When the window is closed or not yet attached, calls fail immediately with structured
//! `ui_unavailable` errors without hanging.

use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self as sync_mpsc, RecvTimeoutError},
    },
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{Context, Window};
use serde_json::{Map, Value, json};

use crate::{
    android::{Link, Via},
    app::Snapshot,
    broadcast::Cast,
    http_mcp::{ToolOutput, ToolProvider},
    live::{place_json, screen_json, status_label},
    plan::{self, Held, Target},
    settings::{CursorChoice, Feed, ThemeChoice},
    shop,
    strategy::{self, Reserve},
    view,
    watch::Status,
    work,
};

use super::{
    Aoi, Tab, UpdateState, equipment, items,
    students::{self, SortDir},
    theme::Theme,
};

/// Default timeout for waiting on a GPUI UI thread response. Kept below `http_mcp`'s
/// 5-second socket I/O timeout so callers always receive a structured JSON-RPC response.
pub const DEFAULT_UI_TIMEOUT: Duration = Duration::from_secs(4);

/// Static work-tab fold keys (excluding dynamic month-end shop folds).
const STATIC_WORK_FOLDS: [&str; 7] = [
    "work:通常アイテム",
    "work:指名手配",
    "work:学園交流会",
    "work:スケジュール",
    "work:任務",
    "work:任務 Hard",
    "work:特別依頼",
];

/// Settings-page fold keys managed in `Aoi::opened`.
const SETTINGS_FOLDS: [&str; 3] = ["restore", "phone-help", "cast-help"];

/// Maximum allowed student level target.
const MAX_LEVEL: u8 = 90;
/// Maximum allowed EX skill level target.
const MAX_EX_SKILL: u8 = 5;
/// Maximum allowed normal/passive/sub skill level target.
const MAX_SKILL: u8 = 10;
/// Maximum allowed equipment tier target.
const MAX_EQUIPMENT_TIER: u8 = 10;
/// Maximum allowed combined star target (★1..★5 -> 1..=5, 固有2..固有4 -> 6..=8).
const MAX_STAR: u8 = 8;

/// Sub-tab specifier parsed from `navigate` before tab resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubTabSpec {
    All,
    Items(items::Sub),
    Equipment(equipment::Sub),
}

/// Accordion fold action for `navigate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldAction {
    pub key: String,
    /// `Some(true)` opens, `Some(false)` closes, `None` toggles.
    pub open: Option<bool>,
}

/// Validated arguments for `navigate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigateArgs {
    pub tab: Option<Tab>,
    pub sub_tab: Option<SubTabSpec>,
    pub settings_open: Option<bool>,
    pub search: Option<String>,
    pub sort_by: Option<students::Column>,
    pub sort_dir: Option<SortDir>,
    pub fold: Option<FoldAction>,
}

/// Top-level data section requested from `get_data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSection {
    Summary,
    Items,
    Equipment,
    Students,
    Shops,
    Plan,
    Work,
}

impl DataSection {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "summary" => Some(Self::Summary),
            "items" => Some(Self::Items),
            "equipment" => Some(Self::Equipment),
            "students" => Some(Self::Students),
            "shops" => Some(Self::Shops),
            "plan" => Some(Self::Plan),
            "work" => Some(Self::Work),
            _ => None,
        }
    }
}

/// Optional sub-section selector for `get_data(section = "work")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkPart {
    All,
    Farm,
    Schools,
    Commissions,
    Bounties,
    Schedule,
    MonthEnd,
    Hard,
}

impl WorkPart {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "farm" | "missions" => Some(Self::Farm),
            "schools" | "scrimmages" => Some(Self::Schools),
            "commissions" => Some(Self::Commissions),
            "bounties" => Some(Self::Bounties),
            "schedule" => Some(Self::Schedule),
            "month_end" => Some(Self::MonthEnd),
            "hard" => Some(Self::Hard),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Farm => "farm",
            Self::Schools => "schools",
            Self::Commissions => "commissions",
            Self::Bounties => "bounties",
            Self::Schedule => "schedule",
            Self::MonthEnd => "month_end",
            Self::Hard => "hard",
        }
    }
}

/// Optional boolean filters for `get_data`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DataFlag {
    #[default]
    None,
    OnlyTargeted,
    OnlyEleph,
    OnlyReserved,
    OnlyShort,
}

/// Validated arguments for `get_data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetDataArgs {
    pub section: DataSection,
    pub query: Option<String>,
    pub shop: Option<String>,
    pub part: WorkPart,
    pub flag: DataFlag,
    pub limit: Option<usize>,
}

/// Student selector passed to `set_target`: SchaleDB ID or student name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StudentSpec {
    Id(i64),
    Name(String),
}

/// Partial update to a student's training `Target`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetPatch {
    pub level: Option<u8>,
    pub skills: Option<[u8; 4]>,
    pub equipment: Option<[u8; 3]>,
    /// `None` keeps existing value, `Some(None)` clears star target, `Some(Some(s))` sets `1..=8`.
    pub star: Option<Option<u8>>,
}

impl TargetPatch {
    fn apply(self, mut base: Target) -> Target {
        if let Some(level) = self.level {
            base.level = level;
        }
        if let Some(skills) = self.skills {
            base.skills = skills;
        }
        if let Some(equipment) = self.equipment {
            base.equipment = equipment;
        }
        if let Some(star) = self.star {
            base.star = star;
        }
        base
    }
}

/// Action requested by `set_target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAction {
    Remove,
    Set(TargetPatch),
}

/// Validated arguments for `set_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetTargetArgs {
    pub student: StudentSpec,
    pub action: TargetAction,
}

/// Validated arguments for `set_reserved`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetReservedArgs {
    pub shop: String,
    pub id: i64,
    pub coin: Option<String>,
    pub reserved: bool,
}

/// Validated arguments for `set_setting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetSettingArgs {
    pub theme: Option<ThemeChoice>,
    pub follow_work: Option<bool>,
    pub overlay: Option<bool>,
    pub cursor: Option<CursorChoice>,
    pub feed: Option<Feed>,
}

/// Typed commands dispatched from HTTP MCP worker threads to the GPUI `Aoi` entity.
#[derive(Debug, Clone)]
pub enum UiCommand {
    GetAppState,
    GetData(GetDataArgs),
    Navigate(NavigateArgs),
    SetPaused { paused: bool },
    SetTarget(SetTargetArgs),
    ReloadPlan,
    SetReserved(SetReservedArgs),
    SetSetting(SetSettingArgs),
    Export,
    ListSaved,
}

struct UiRequest {
    command: UiCommand,
    reply: sync_mpsc::SyncSender<Result<Value, Value>>,
}

/// Receiver side attached to a live `Aoi` entity via `Aoi::attach_ui_bridge`.
pub struct UiCommandReceiver {
    rx: mpsc::UnboundedReceiver<UiRequest>,
}

/// Thread-safe handle used by HTTP MCP threads to inspect and control the live GPUI `Aoi` window.
#[derive(Clone)]
pub struct UiBridge {
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<UiRequest>>>>,
    timeout: Duration,
}

impl UiBridge {
    /// Creates a connected `(UiBridge, UiCommandReceiver)` pair with `DEFAULT_UI_TIMEOUT`.
    pub fn new() -> (Self, UiCommandReceiver) {
        let (tx, rx) = mpsc::unbounded();
        let bridge = Self {
            sender: Arc::new(Mutex::new(Some(tx))),
            timeout: DEFAULT_UI_TIMEOUT,
        };
        (bridge, UiCommandReceiver { rx })
    }

    /// Creates a bridge representing a closed or unstarted UI window.
    pub fn disconnected() -> Self {
        Self {
            sender: Arc::new(Mutex::new(None)),
            timeout: DEFAULT_UI_TIMEOUT,
        }
    }

    /// Overrides the response timeout (useful for deterministic unit tests).
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Marks the bridge closed so subsequent calls fail immediately with `ui_unavailable`.
    pub fn close(&self) {
        let mut guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
        guard.take();
    }

    /// Enqueues `command` on the GPUI channel without blocking, returning the oneshot receiver
    /// for its result. Fails immediately with `ui_unavailable` if the UI is already closed.
    fn send_command(
        &self,
        command: UiCommand,
    ) -> Result<sync_mpsc::Receiver<Result<Value, Value>>, Value> {
        let (reply_tx, reply_rx) = sync_mpsc::sync_channel(1);
        let sent = {
            let mut guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_ref() {
                Some(tx) => {
                    if tx
                        .unbounded_send(UiRequest {
                            command,
                            reply: reply_tx,
                        })
                        .is_ok()
                    {
                        true
                    } else {
                        guard.take();
                        false
                    }
                }
                None => false,
            }
        };
        if sent {
            Ok(reply_rx)
        } else {
            Err(ui_unavailable_error())
        }
    }

    /// Waits up to `self.timeout` for a previously enqueued command's reply.
    fn recv_reply(
        &self,
        reply_rx: &sync_mpsc::Receiver<Result<Value, Value>>,
    ) -> Result<Value, Value> {
        match reply_rx.recv_timeout(self.timeout) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Disconnected) => {
                self.close();
                Err(ui_unavailable_error())
            }
            Err(RecvTimeoutError::Timeout) => Err(error_json(
                "ui_timeout",
                "Aoi の UI スレッドがタイムアウト時間内に応答しませんでした",
            )),
        }
    }

    /// Dispatches `command` to the GPUI UI thread and waits up to `self.timeout` for the reply.
    pub fn execute(&self, command: UiCommand) -> Result<Value, Value> {
        let reply_rx = self.send_command(command)?;
        self.recv_reply(&reply_rx)
    }
}

fn error_json(code: &'static str, message: impl Into<String>) -> Value {
    json!({
        "error": code,
        "message": message.into(),
    })
}

fn ui_unavailable_error() -> Value {
    error_json(
        "ui_unavailable",
        "Aoi のウィンドウが閉じているか、まだ起動していません",
    )
}

fn parse_tab(raw: &str) -> Option<Tab> {
    match raw {
        "items" => Some(Tab::Items),
        "equipment" => Some(Tab::Equipment),
        "shops" => Some(Tab::Shops),
        "students" => Some(Tab::Students),
        "plan" => Some(Tab::Plan),
        "work" => Some(Tab::Work),
        _ => None,
    }
}

fn parse_sub_tab(raw: &str) -> Option<SubTabSpec> {
    match raw {
        "all" => Some(SubTabSpec::All),
        "skills" => Some(SubTabSpec::Items(items::Sub::Skills)),
        "ooparts" => Some(SubTabSpec::Items(items::Sub::Ooparts)),
        "currency" => Some(SubTabSpec::Items(items::Sub::Currency)),
        "blueprints" => Some(SubTabSpec::Equipment(equipment::Sub::Blueprints)),
        "enhancements" => Some(SubTabSpec::Equipment(equipment::Sub::Enhancements)),
        _ => None,
    }
}

fn parse_sort_column(raw: &str) -> Option<students::Column> {
    match raw {
        "level" => Some(students::Column::Level),
        "star" => Some(students::Column::Star),
        "skills" => Some(students::Column::Skills),
        "equipment" => Some(students::Column::Equipment),
        "gear" => Some(students::Column::Gear),
        "ability" => Some(students::Column::Ability),
        "bond" => Some(students::Column::Bond),
        _ => None,
    }
}

fn parse_sort_dir(raw: &str) -> Option<SortDir> {
    match raw {
        "desc" => Some(SortDir::Desc),
        "asc" => Some(SortDir::Asc),
        _ => None,
    }
}

fn theme_to_str(choice: ThemeChoice) -> &'static str {
    match choice {
        ThemeChoice::Auto => "system",
        ThemeChoice::Light => "light",
        ThemeChoice::Dark => "dark",
    }
}

fn parse_theme(raw: &str) -> Option<ThemeChoice> {
    match raw {
        "system" | "auto" => Some(ThemeChoice::Auto),
        "light" => Some(ThemeChoice::Light),
        "dark" => Some(ThemeChoice::Dark),
        _ => None,
    }
}

fn cursor_to_str(choice: CursorChoice) -> &'static str {
    match choice {
        CursorChoice::None => "none",
        CursorChoice::Blue => "blue",
        CursorChoice::Red => "red",
        CursorChoice::Green => "green",
    }
}

fn parse_cursor(raw: &str) -> Option<CursorChoice> {
    match raw {
        "none" => Some(CursorChoice::None),
        "blue" => Some(CursorChoice::Blue),
        "red" => Some(CursorChoice::Red),
        "green" => Some(CursorChoice::Green),
        _ => None,
    }
}

fn feed_to_str(feed: Feed) -> &'static str {
    match feed {
        Feed::Window => "window",
        Feed::Phone => "phone",
        Feed::Cast => "cast",
    }
}

fn parse_feed(raw: &str) -> Option<Feed> {
    match raw {
        "window" => Some(Feed::Window),
        "phone" => Some(Feed::Phone),
        "cast" => Some(Feed::Cast),
        _ => None,
    }
}

fn phone_json(phone: &Link) -> Value {
    let line = view::phone_line(phone);
    match phone {
        Link::Unpaired => json!({ "state": "unpaired", "line": line }),
        Link::Pairing { .. } => json!({ "state": "pairing", "has_qr": true, "line": line }),
        Link::Searching { device } => {
            json!({ "state": "searching", "device": device, "line": line })
        }
        Link::Allowing => json!({ "state": "allowing", "line": line }),
        Link::Streaming { device, via } => json!({
            "state": "streaming",
            "device": device,
            "via": match via {
                Via::Usb => "usb",
                Via::Wifi => "wifi",
            },
            "line": line,
        }),
        Link::Stopped { device } => json!({ "state": "stopped", "device": device, "line": line }),
        Link::Failed { message } => json!({ "state": "failed", "message": message, "line": line }),
    }
}

fn cast_json(cast: &Cast) -> Value {
    let line = view::cast_line(cast);
    let note = view::cast_note(cast);
    match cast {
        Cast::Off => json!({ "state": "off", "line": line, "note": note }),
        Cast::Waiting { url, problem, .. } => json!({
            "state": "waiting",
            "url": url,
            "has_qr": true,
            "problem": problem,
            "line": line,
            "note": note,
        }),
        Cast::Receiving { from, sideways } => json!({
            "state": "receiving",
            "from": from,
            "sideways": sideways,
            "line": line,
            "note": note,
        }),
        Cast::Failed { message } => json!({
            "state": "failed",
            "message": message,
            "line": line,
            "note": note,
        }),
    }
}

fn update_state_json(update: &UpdateState) -> Value {
    match update {
        UpdateState::Available(check) => json!({
            "kind": "available",
            "current": check.current,
            "latest": check.latest,
            "installs": check.installs,
            "text": view::update_text(&view::UpdateState::Available {
                current: check.current.clone(),
                latest: check.latest.clone().unwrap_or_default(),
            }),
        }),
        UpdateState::Installing(check) => json!({
            "kind": "installing",
            "current": check.current,
            "latest": check.latest,
            "text": view::update_text(&view::UpdateState::Installing {
                latest: check.latest.clone().unwrap_or_default(),
            }),
        }),
        UpdateState::Failed(error) => json!({
            "kind": "failed",
            "error": error,
            "text": view::update_text(&view::UpdateState::Failed {
                error: error.clone(),
            }),
        }),
    }
}

fn parse_u8_range(value: &Value, min: u8, max: u8, field: &str) -> Result<u8, Value> {
    let parsed = value
        .as_u64()
        .and_then(|n| u8::try_from(n).ok())
        .filter(|&n| (min..=max).contains(&n));
    parsed.ok_or_else(|| {
        error_json(
            "invalid_target",
            format!("{field} は {min}〜{max} の整数で指定してください"),
        )
    })
}

fn parse_optional_string(args: &Map<String, Value>, key: &str) -> Result<Option<String>, Value> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(error_json(
            "invalid_arguments",
            format!("{key} は文字列で指定してください"),
        )),
    }
}

fn parse_optional_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, Value> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(error_json(
            "invalid_arguments",
            format!("{key} は真偽値（true / false）で指定してください"),
        )),
    }
}

fn parse_fold_arg(raw: &Value) -> Result<FoldAction, Value> {
    match raw {
        Value::String(key) => {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Err(error_json(
                    "invalid_fold",
                    "fold のキーは空でない文字列で指定してください",
                ));
            }
            Ok(FoldAction {
                key: trimmed.to_owned(),
                open: None,
            })
        }
        Value::Object(obj) => {
            let Some(key) = obj
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(error_json(
                    "invalid_fold",
                    "fold.key は空でない文字列で指定してください",
                ));
            };
            let open = match obj.get("open") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => {
                    return Err(error_json(
                        "invalid_fold",
                        "fold.open は真偽値（true / false）で指定してください",
                    ));
                }
            };
            Ok(FoldAction {
                key: key.to_owned(),
                open,
            })
        }
        _ => Err(error_json(
            "invalid_fold",
            "fold は {\"key\": \"...\", \"open\": true|false} またはキー文字列で指定してください",
        )),
    }
}

fn parse_navigate_args(args: &Map<String, Value>) -> Result<NavigateArgs, Value> {
    let tab = match args.get("tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_tab(s).ok_or_else(|| {
            error_json(
                "invalid_tab",
                "tab は \"items\" / \"equipment\" / \"shops\" / \"students\" / \"plan\" / \"work\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_tab",
                "tab は文字列で指定してください",
            ));
        }
    };

    let sub_tab = match args.get("sub_tab") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_sub_tab(s).ok_or_else(|| {
            error_json(
                "invalid_sub_tab",
                "sub_tab は items(\"all\"/\"skills\"/\"ooparts\"/\"currency\") または equipment(\"all\"/\"blueprints\"/\"enhancements\") を指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_sub_tab",
                "sub_tab は文字列で指定してください",
            ));
        }
    };

    if let (Some(tab), Some(sub)) = (tab, sub_tab) {
        match (tab, sub) {
            (Tab::Items, SubTabSpec::All | SubTabSpec::Items(_))
            | (Tab::Equipment, SubTabSpec::All | SubTabSpec::Equipment(_)) => {}
            (Tab::Items | Tab::Equipment, _) => {
                return Err(error_json(
                    "invalid_sub_tab",
                    format!("tab \"{}\" では指定された sub_tab を使えません", tab.id()),
                ));
            }
            _ => {
                return Err(error_json(
                    "invalid_arguments",
                    "sub_tab は \"items\" または \"equipment\" タブでのみ指定できます",
                ));
            }
        }
    }

    let settings_open = parse_optional_bool(args, "settings_open")?;
    let search = parse_optional_string(args, "search")?;

    let sort_by = match args.get("sort_by") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_sort_column(s).ok_or_else(|| {
            error_json(
                "invalid_sort_by",
                "sort_by は \"level\" / \"star\" / \"skills\" / \"equipment\" / \"gear\" / \"ability\" / \"bond\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_sort_by",
                "sort_by は文字列で指定してください",
            ));
        }
    };

    let sort_dir = match args.get("sort_dir") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_sort_dir(s).ok_or_else(|| {
            error_json(
                "invalid_sort_dir",
                "sort_dir は \"desc\" / \"asc\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_sort_dir",
                "sort_dir は文字列（\"desc\" / \"asc\"）で指定してください",
            ));
        }
    };

    let fold = match args.get("fold") {
        None | Some(Value::Null) => None,
        Some(raw) => Some(parse_fold_arg(raw)?),
    };

    if tab.is_none()
        && sub_tab.is_none()
        && settings_open.is_none()
        && search.is_none()
        && sort_by.is_none()
        && sort_dir.is_none()
        && fold.is_none()
    {
        return Err(error_json(
            "invalid_arguments",
            "tab / sub_tab / settings_open / search / sort_by / sort_dir / fold のいずれか 1 つ以上を指定してください",
        ));
    }

    Ok(NavigateArgs {
        tab,
        sub_tab,
        settings_open,
        search,
        sort_by,
        sort_dir,
        fold,
    })
}

fn parse_get_data_args(args: &Map<String, Value>) -> Result<GetDataArgs, Value> {
    let section = match args.get("section").and_then(Value::as_str) {
        Some(raw) => DataSection::parse(raw).ok_or_else(|| {
            error_json(
                "invalid_section",
                "section は \"summary\" / \"items\" / \"equipment\" / \"students\" / \"shops\" / \"plan\" / \"work\" のいずれかを指定してください",
            )
        })?,
        None => {
            return Err(error_json(
                "invalid_section",
                "section は必須です（\"summary\" / \"items\" / \"equipment\" / \"students\" / \"shops\" / \"plan\" / \"work\"）",
            ));
        }
    };

    let query = parse_optional_string(args, "query")?;
    let shop = parse_optional_string(args, "shop")?;

    let part = match args.get("part") {
        None | Some(Value::Null) => WorkPart::All,
        Some(Value::String(raw)) => {
            if section != DataSection::Work {
                return Err(error_json(
                    "invalid_arguments",
                    "part は section=\"work\" でのみ指定できます",
                ));
            }
            WorkPart::parse(raw).ok_or_else(|| {
                error_json(
                    "invalid_part",
                    "part は \"all\" / \"farm\" / \"schools\" / \"commissions\" / \"bounties\" / \"schedule\" / \"month_end\" / \"hard\" のいずれかを指定してください",
                )
            })?
        }
        Some(_) => {
            return Err(error_json(
                "invalid_part",
                "part は文字列で指定してください",
            ));
        }
    };

    let only_targeted = parse_optional_bool(args, "only_targeted")?.unwrap_or(false);
    let only_eleph = parse_optional_bool(args, "only_eleph")?.unwrap_or(false);
    let only_reserved = parse_optional_bool(args, "only_reserved")?.unwrap_or(false);
    let only_short = parse_optional_bool(args, "only_short")?.unwrap_or(false);

    let flag = match (only_targeted, only_eleph, only_reserved, only_short) {
        (false, false, false, false) => DataFlag::None,
        (true, false, false, false) if section == DataSection::Students => DataFlag::OnlyTargeted,
        (false, true, false, false) if section == DataSection::Items => DataFlag::OnlyEleph,
        (false, false, true, false) if section == DataSection::Work => DataFlag::OnlyReserved,
        (false, false, false, true) if section == DataSection::Plan => DataFlag::OnlyShort,
        _ => {
            return Err(error_json(
                "invalid_arguments",
                "指定されたフィルタフラグはその section と組み合わせできません",
            ));
        }
    };

    let limit = match args.get("limit") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed = v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= 1);
            let Some(limit) = parsed else {
                return Err(error_json(
                    "invalid_arguments",
                    "limit は 1 以上の整数で指定してください",
                ));
            };
            Some(limit)
        }
    };

    Ok(GetDataArgs {
        section,
        query,
        shop,
        part,
        flag,
        limit,
    })
}

fn parse_student_spec(raw: &Value) -> Result<StudentSpec, Value> {
    match raw {
        Value::Number(n) => n.as_i64().map(StudentSpec::Id).ok_or_else(|| {
            error_json(
                "invalid_student",
                "student は生徒の整数 ID または名前（文字列）で指定してください",
            )
        }),
        Value::String(name) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                Err(error_json(
                    "invalid_student",
                    "student に空文字は指定できません",
                ))
            } else {
                Ok(StudentSpec::Name(trimmed.to_owned()))
            }
        }
        _ => Err(error_json(
            "invalid_student",
            "student は生徒の整数 ID または名前（文字列）で指定してください",
        )),
    }
}

fn parse_target_patch(obj: &Map<String, Value>) -> Result<TargetPatch, Value> {
    for key in obj.keys() {
        if !matches!(key.as_str(), "level" | "skills" | "equipment" | "star") {
            return Err(error_json(
                "invalid_target",
                format!(
                    "target に不明な項目 \"{key}\" があります（level / skills / equipment / star のみ指定可能）"
                ),
            ));
        }
    }

    let level = match obj.get("level") {
        None => None,
        Some(v) => Some(parse_u8_range(v, 1, MAX_LEVEL, "level")?),
    };

    let skills = match obj.get("skills") {
        None => None,
        Some(Value::Array(arr)) if arr.len() == 4 => {
            let ex = parse_u8_range(&arr[0], 1, MAX_EX_SKILL, "skills[0] (EX)")?;
            let n = parse_u8_range(&arr[1], 1, MAX_SKILL, "skills[1] (N)")?;
            let p = parse_u8_range(&arr[2], 1, MAX_SKILL, "skills[2] (P)")?;
            let s = parse_u8_range(&arr[3], 1, MAX_SKILL, "skills[3] (S)")?;
            Some([ex, n, p, s])
        }
        Some(_) => {
            return Err(error_json(
                "invalid_target",
                "skills は [EX(1〜5), N(1〜10), P(1〜10), S(1〜10)] の長さ 4 の整数配列で指定してください",
            ));
        }
    };

    let equipment = match obj.get("equipment") {
        None => None,
        Some(Value::Array(arr)) if arr.len() == 3 => {
            let e1 = parse_u8_range(&arr[0], 1, MAX_EQUIPMENT_TIER, "equipment[0]")?;
            let e2 = parse_u8_range(&arr[1], 1, MAX_EQUIPMENT_TIER, "equipment[1]")?;
            let e3 = parse_u8_range(&arr[2], 1, MAX_EQUIPMENT_TIER, "equipment[2]")?;
            Some([e1, e2, e3])
        }
        Some(_) => {
            return Err(error_json(
                "invalid_target",
                "equipment は [装備1(1〜10), 装備2(1〜10), 装備3(1〜10)] の長さ 3 の整数配列で指定してください",
            ));
        }
    };

    let star = match obj.get("star") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(parse_u8_range(v, 1, MAX_STAR, "star")?)),
    };

    Ok(TargetPatch {
        level,
        skills,
        equipment,
        star,
    })
}

fn parse_set_target_args(args: &Map<String, Value>) -> Result<SetTargetArgs, Value> {
    let Some(student_raw) = args.get("student") else {
        return Err(error_json(
            "invalid_student",
            "student は必須です（生徒の整数 ID または名前を指定してください）",
        ));
    };
    let student = parse_student_spec(student_raw)?;
    let remove = parse_optional_bool(args, "remove")?.unwrap_or(false);

    let action = match (remove, args.get("target")) {
        (true, None | Some(Value::Null)) | (false, Some(Value::Null)) => TargetAction::Remove,
        (true, Some(_)) => {
            return Err(error_json(
                "invalid_arguments",
                "remove: true と target オブジェクトは同時に指定できません",
            ));
        }
        (false, None) => TargetAction::Set(TargetPatch::default()),
        (false, Some(Value::Object(obj))) => TargetAction::Set(parse_target_patch(obj)?),
        (false, Some(_)) => {
            return Err(error_json(
                "invalid_target",
                "target はオブジェクト（{level, skills, equipment, star}）または null で指定してください",
            ));
        }
    };

    Ok(SetTargetArgs { student, action })
}

fn parse_set_reserved_args(args: &Map<String, Value>) -> Result<SetReservedArgs, Value> {
    let Some(shop_raw) = args
        .get("shop")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(error_json(
            "invalid_reserve_key",
            "shop は必須です（例: \"任務 Hard\", \"総力戦\", \"大決戦\", \"合同火力演習\", \"指名手配\", \"熟達証書\"）",
        ));
    };
    let shop = if shop_raw.eq_ignore_ascii_case("hard") {
        work::HARD.to_owned()
    } else {
        shop_raw.to_owned()
    };

    let Some(id) = args.get("id").and_then(Value::as_i64) else {
        return Err(error_json(
            "invalid_reserve_key",
            "id はカードの整数 ID（アイテムまたは生徒の神名文字 ID）で指定してください",
        ));
    };

    let coin = match args.get("coin") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) => {
            let trimmed = c.trim();
            if trimmed.is_empty() {
                return Err(error_json(
                    "invalid_reserve_key",
                    "coin に空文字は指定できません",
                ));
            }
            Some(trimmed.to_owned())
        }
        Some(_) => {
            return Err(error_json(
                "invalid_reserve_key",
                "coin は文字列で指定してください",
            ));
        }
    };

    let Some(reserved) = args.get("reserved").and_then(Value::as_bool) else {
        return Err(error_json(
            "invalid_arguments",
            "reserved は真偽値（true / false）で指定してください",
        ));
    };

    Ok(SetReservedArgs {
        shop,
        id,
        coin,
        reserved,
    })
}

fn parse_set_setting_args(args: &Map<String, Value>) -> Result<SetSettingArgs, Value> {
    let theme = match args.get("theme") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_theme(s).ok_or_else(|| {
            error_json(
                "invalid_theme",
                "theme は \"system\" / \"light\" / \"dark\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_theme",
                "theme は文字列（\"system\" / \"light\" / \"dark\"）で指定してください",
            ));
        }
    };

    let follow_work = parse_optional_bool(args, "follow_work")?;
    let overlay = parse_optional_bool(args, "overlay")?;

    let cursor = match args.get("cursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_cursor(s).ok_or_else(|| {
            error_json(
                "invalid_cursor",
                "cursor は \"none\" / \"blue\" / \"red\" / \"green\" のいずれかを指定してください",
            )
        })?),
        Some(_) => {
            return Err(error_json(
                "invalid_cursor",
                "cursor は文字列（\"none\" / \"blue\" / \"red\" / \"green\"）で指定してください",
            ));
        }
    };

    let feed = match args.get("feed") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let parsed = parse_feed(s).ok_or_else(|| {
                error_json(
                    "invalid_feed",
                    "feed は \"window\" / \"phone\" / \"cast\" のいずれかを指定してください",
                )
            })?;
            if !Feed::offered()
                .iter()
                .any(|(offered, _)| *offered == parsed)
            {
                return Err(error_json(
                    "unsupported_setting",
                    format!("この OS では feed \"{s}\" は選択できません"),
                ));
            }
            Some(parsed)
        }
        Some(_) => {
            return Err(error_json(
                "invalid_feed",
                "feed は文字列（\"window\" / \"phone\" / \"cast\"）で指定してください",
            ));
        }
    };

    if theme.is_none()
        && follow_work.is_none()
        && overlay.is_none()
        && cursor.is_none()
        && feed.is_none()
    {
        return Err(error_json(
            "invalid_arguments",
            "theme / follow_work / overlay / cursor / feed のいずれか 1 つ以上を指定してください",
        ));
    }

    Ok(SetSettingArgs {
        theme,
        follow_work,
        overlay,
        cursor,
        feed,
    })
}

fn resolve_student(roster: &[(i64, String)], spec: &StudentSpec) -> Result<(i64, String), Value> {
    match spec {
        StudentSpec::Id(id) => roster
            .iter()
            .find(|(sid, _)| sid == id)
            .cloned()
            .ok_or_else(|| {
                error_json(
                    "unknown_student",
                    format!("ID {id} の生徒はデータに見つかりません"),
                )
            }),
        StudentSpec::Name(name) => {
            if let Some(exact) = roster.iter().find(|(_, sname)| sname == name) {
                return Ok(exact.clone());
            }
            let folded = view::fold(name);
            let matches: Vec<&(i64, String)> = roster
                .iter()
                .filter(|(_, sname)| view::fold(sname) == folded)
                .collect();
            match matches.as_slice() {
                [single] => Ok((*single).clone()),
                [] => Err(error_json(
                    "unknown_student",
                    format!("生徒「{name}」はデータに見つかりません"),
                )),
                many => Err(json!({
                    "error": "ambiguous_student",
                    "message": format!("生徒名「{name}」の候補が複数あります。ID で指定してください"),
                    "candidates": many.iter().map(|(id, n)| json!({ "id": id, "name": n })).collect::<Vec<_>>(),
                })),
            }
        }
    }
}

fn need_short(need: u64, have: Option<Held>) -> Option<u64> {
    let held = have?.amount();
    Some(need.saturating_sub(held))
}

fn build_data_summary(snapshot: &Snapshot) -> Value {
    let plan_short = snapshot
        .plan
        .iter()
        .filter(|row| need_short(row.need, row.have).is_some_and(|short| short > 0))
        .count();
    let hard_reserved = snapshot.hard.iter().filter(|c| c.reserved).count();
    let hard_daily_ap = view::hard_cost(&snapshot.hard);
    let month_end_reserved: usize = snapshot
        .month_end
        .iter()
        .map(|s| s.cards.iter().filter(|c| c.reserved).count())
        .sum();
    let targets: Vec<Value> = snapshot
        .targets
        .iter()
        .map(|t| {
            json!({
                "id": t.id,
                "name": t.name,
                "target": t.target,
                "has_training": t.training.is_some(),
            })
        })
        .collect();
    json!({
        "section": "summary",
        "credits": snapshot.credits,
        "read_at": snapshot.read_at,
        "counts": {
            "items": snapshot.items.len(),
            "equipment": snapshot.equipment.len(),
            "shops": snapshot.shops.len(),
            "students": snapshot.students.len(),
            "targets": snapshot.targets.len(),
            "reserved": snapshot.reserved.len(),
            "plan_needs": snapshot.plan.len(),
            "plan_short": plan_short,
            "plan_blueprints": snapshot.blueprints.len(),
            "plan_unknowns": snapshot.plan_unknown.len(),
            "plan_procure": snapshot.procure.len(),
            "hard_cards": snapshot.hard.len(),
            "hard_reserved": hard_reserved,
            "hard_daily_ap": hard_daily_ap,
            "month_end_shops": snapshot.month_end.len(),
            "month_end_reserved": month_end_reserved,
        },
        "plan_version": snapshot.plan_version,
        "plan_behind": snapshot.plan_behind,
        "plan_behind_text": snapshot
            .plan_behind
            .as_ref()
            .map(|b| view::behind_text(Some(b))),
        "targets": targets,
        "keep_error": snapshot.keep_error,
    })
}

fn build_data_items(snapshot: &Snapshot, args: &GetDataArgs) -> Value {
    let query = args.query.as_deref().unwrap_or("");
    let filtered: Vec<_> = view::filter_rows(&snapshot.items, query)
        .into_iter()
        .filter(|row| args.flag != DataFlag::OnlyEleph || row.eleph)
        .collect();
    let total = filtered.len();
    let take = args.limit.map_or(total, |limit| limit.min(total));
    let rows: Vec<Value> = filtered
        .into_iter()
        .take(take)
        .map(|row| {
            json!({
                "id": row.id,
                "name": row.name,
                "count": row.count,
                "count_text": view::format_count(row.count),
                "tier": row.tier,
                "rarity": row.rarity,
                "eleph": row.eleph,
            })
        })
        .collect();
    json!({
        "section": "items",
        "read_at": snapshot.read_at.items,
        "total": total,
        "returned": rows.len(),
        "items": rows,
    })
}

fn build_data_equipment(snapshot: &Snapshot, args: &GetDataArgs) -> Value {
    let query = args.query.as_deref().unwrap_or("");
    let filtered = view::filter_rows(&snapshot.equipment, query);
    let total = filtered.len();
    let take = args.limit.map_or(total, |limit| limit.min(total));
    let rows: Vec<Value> = filtered
        .into_iter()
        .take(take)
        .map(|row| {
            json!({
                "id": row.id,
                "name": row.name,
                "count": row.count,
                "count_text": view::format_count(row.count),
                "tier": row.tier,
                "rarity": row.rarity,
            })
        })
        .collect();
    json!({
        "section": "equipment",
        "read_at": snapshot.read_at.equipment,
        "total": total,
        "returned": rows.len(),
        "equipment": rows,
    })
}

fn build_data_students(
    snapshot: &Snapshot,
    args: &GetDataArgs,
    sort_by: students::Column,
    sort_dir: SortDir,
) -> Value {
    let query = args.query.as_deref().unwrap_or("");
    let targets: BTreeMap<i64, Target> = snapshot.targets();
    let filtered = view::filter_rows(&snapshot.students, query);
    let sorted: Vec<_> = view::sort_students_by(filtered, sort_by.key(), sort_dir == SortDir::Asc)
        .into_iter()
        .filter(|row| args.flag != DataFlag::OnlyTargeted || targets.contains_key(&row.id))
        .collect();
    let total = sorted.len();
    let take = args.limit.map_or(total, |limit| limit.min(total));
    let rows: Vec<Value> = sorted
        .into_iter()
        .take(take)
        .map(|row| {
            let target = targets.get(&row.id).copied();
            json!({
                "id": row.id,
                "name": row.name,
                "star": plan::star_of(&row.training),
                "training": row.training,
                "targeted": target.is_some(),
                "target": target,
            })
        })
        .collect();
    json!({
        "section": "students",
        "read_at": snapshot.read_at.students,
        "sort": {
            "column": sort_by.id(),
            "direction": sort_dir.id(),
        },
        "total": total,
        "returned": rows.len(),
        "students": rows,
    })
}

fn build_data_shops(snapshot: &Snapshot, args: &GetDataArgs) -> Value {
    let query = args.query.as_deref().unwrap_or("");
    let mut shops: Vec<shop::ShopRow> = if query.trim().is_empty() {
        snapshot.shops.clone()
    } else {
        view::filter_shops(&snapshot.shops, query)
    };
    if let Some(shop_name) = &args.shop {
        shops.retain(|s| s.name == *shop_name);
    }
    let total = shops.len();
    if let Some(limit) = args.limit {
        shops.truncate(limit);
    }
    json!({
        "section": "shops",
        "total": total,
        "returned": shops.len(),
        "shops": shops,
    })
}

fn build_data_plan(snapshot: &Snapshot, args: &GetDataArgs) -> Value {
    let needs: Vec<Value> = snapshot
        .plan
        .iter()
        .filter_map(|row| {
            let short = need_short(row.need, row.have);
            if args.flag == DataFlag::OnlyShort && short.is_none_or(|s| s == 0) {
                return None;
            }
            Some(json!({
                "kind": row.kind,
                "id": row.id,
                "name": row.name,
                "family": row.family,
                "need": row.need,
                "have": row.have,
                "short": short,
            }))
        })
        .collect();
    let places: Vec<work::PlaceRow> = snapshot
        .work
        .bounties
        .iter()
        .map(work::BountyRow::place)
        .chain(snapshot.work.scrimmages.iter().cloned())
        .collect();
    let daily_candidates: Vec<Value> = view::bounty_candidates(&snapshot.plan, &places)
        .into_iter()
        .map(|c| {
            json!({
                "id": c.id,
                "name": c.name,
                "short": c.short,
                "places": c.places,
            })
        })
        .collect();
    json!({
        "section": "plan",
        "plan_version": snapshot.plan_version,
        "plan_behind": snapshot.plan_behind,
        "plan_behind_text": snapshot
            .plan_behind
            .as_ref()
            .map(|b| view::behind_text(Some(b))),
        "targets": snapshot.targets,
        "needs": needs,
        "blueprints": snapshot.blueprints,
        "unknowns": snapshot.plan_unknown,
        "procure": snapshot.procure,
        "daily_candidates": daily_candidates,
    })
}

fn filter_month_end(snapshot: &Snapshot, args: &GetDataArgs) -> Vec<strategy::PlanShop> {
    snapshot
        .month_end
        .iter()
        .filter(|s| args.shop.as_deref().is_none_or(|name| s.name == name))
        .map(|s| {
            if args.flag == DataFlag::OnlyReserved {
                let mut cloned = s.clone();
                cloned.cards.retain(|c| c.reserved);
                cloned
            } else {
                s.clone()
            }
        })
        .collect()
}

fn filter_hard(snapshot: &Snapshot, args: &GetDataArgs) -> (usize, Vec<work::HardCard>) {
    let mut cards: Vec<work::HardCard> = snapshot
        .hard
        .iter()
        .filter(|c| args.flag != DataFlag::OnlyReserved || c.reserved)
        .cloned()
        .collect();
    let total = cards.len();
    if let Some(limit) = args.limit {
        cards.truncate(limit);
    }
    (total, cards)
}

fn build_data_work(snapshot: &Snapshot, args: &GetDataArgs) -> Value {
    let hard_daily_ap = view::hard_cost(&snapshot.hard);
    match args.part {
        WorkPart::All => {
            let month_end = filter_month_end(snapshot, args);
            let (hard_total, hard) = filter_hard(snapshot, args);
            let schedule = view::schedule_schools(&snapshot.kinds.schools);
            let reserved: Vec<&Reserve> = snapshot.reserved.iter().collect();
            json!({
                "section": "work",
                "part": "all",
                "slots": snapshot.work.slots,
                "farm": snapshot.work.farm,
                "schools": snapshot.work.schools,
                "scrimmages": snapshot.work.scrimmages,
                "commissions": snapshot.work.commissions,
                "bounties": snapshot.work.bounties,
                "schedule": schedule,
                "month_end": month_end,
                "hard_total": hard_total,
                "hard": hard,
                "hard_daily_ap": hard_daily_ap,
                "reserved": reserved,
            })
        }
        WorkPart::Farm => json!({
            "section": "work",
            "part": args.part.as_str(),
            "slots": snapshot.work.slots,
            "farm": snapshot.work.farm,
        }),
        WorkPart::Schools => json!({
            "section": "work",
            "part": args.part.as_str(),
            "schools": snapshot.work.schools,
            "scrimmages": snapshot.work.scrimmages,
        }),
        WorkPart::Commissions => json!({
            "section": "work",
            "part": args.part.as_str(),
            "commissions": snapshot.work.commissions,
        }),
        WorkPart::Bounties => json!({
            "section": "work",
            "part": args.part.as_str(),
            "bounties": snapshot.work.bounties,
        }),
        WorkPart::Schedule => json!({
            "section": "work",
            "part": args.part.as_str(),
            "schedule": view::schedule_schools(&snapshot.kinds.schools),
        }),
        WorkPart::MonthEnd => {
            let month_end = filter_month_end(snapshot, args);
            json!({
                "section": "work",
                "part": args.part.as_str(),
                "month_end": month_end,
            })
        }
        WorkPart::Hard => {
            let (hard_total, hard) = filter_hard(snapshot, args);
            json!({
                "section": "work",
                "part": args.part.as_str(),
                "total": hard_total,
                "returned": hard.len(),
                "hard": hard,
                "hard_daily_ap": hard_daily_ap,
            })
        }
    }
}

impl Aoi {
    /// Attaches a `UiCommandReceiver` to this `Aoi` window so HTTP MCP tools execute safely
    /// on the GPUI UI thread and immediately re-render via `cx.notify()`.
    pub fn attach_ui_bridge(
        &mut self,
        receiver: UiCommandReceiver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.weak_entity();
        let mut rx = receiver.rx;
        let task = window.spawn(cx, async move |cx| {
            while let Some(request) = rx.next().await {
                let UiRequest { command, reply } = request;
                let outcome = entity.update_in(cx, |this, window, cx| {
                    this.handle_ui_command(command, window, cx)
                });
                if let Ok(result) = outcome {
                    let _ = reply.send(result);
                } else {
                    let _ = reply.send(Err(ui_unavailable_error()));
                    break;
                }
            }
        });
        self.ui_mcp_task = Some(task);
    }

    fn handle_ui_command(
        &mut self,
        command: UiCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        match command {
            UiCommand::GetAppState => Ok(self.app_state_json(cx)),
            UiCommand::GetData(args) => Ok(self.mcp_get_data(&args)),
            UiCommand::Navigate(args) => self.mcp_navigate(args, cx),
            UiCommand::SetPaused { paused } => Ok(self.mcp_set_paused(paused, cx)),
            UiCommand::SetTarget(args) => self.mcp_set_target(&args, cx),
            UiCommand::ReloadPlan => Ok(self.mcp_reload_plan(cx)),
            UiCommand::SetReserved(args) => self.mcp_set_reserved(&args, cx),
            UiCommand::SetSetting(args) => self.mcp_set_setting(args, window, cx),
            UiCommand::Export => self.mcp_export(cx),
            UiCommand::ListSaved => Ok(self.mcp_list_saved()),
        }
    }

    fn sync_from_core(&mut self) {
        self.shown = self.core.snapshot();
        self.live = self.core.live();
        if self.shown.plan_version != self.paid_for {
            self.paid_for = self.shown.plan_version;
            self.payments.clear();
        }
    }

    fn page_json(&self) -> Value {
        let sub_tab = match self.tab {
            Tab::Items => Some(self.items_sub.id()),
            Tab::Equipment => Some(self.equipment_sub.id()),
            _ => None,
        };
        let active_view = if self.settings_open {
            "settings".to_owned()
        } else {
            match sub_tab {
                Some(sub) => format!("{}.{sub}", self.tab.id()),
                None => self.tab.id().to_owned(),
            }
        };
        json!({
            "tab": self.tab.id(),
            "tab_label": self.tab.name(),
            "sub_tab": sub_tab,
            "items_sub_tab": self.items_sub.id(),
            "equipment_sub_tab": self.equipment_sub.id(),
            "settings_open": self.settings_open,
            "active_view": active_view,
        })
    }

    fn available_work_folds(&self) -> Vec<String> {
        let mut folds: Vec<String> = STATIC_WORK_FOLDS.iter().map(|&s| s.to_owned()).collect();
        if self.shown.month_end.is_empty() {
            folds.extend(
                strategy::SHOPS
                    .iter()
                    .map(|shop| format!("work:月末:{shop}")),
            );
        } else {
            folds.extend(
                self.shown
                    .month_end
                    .iter()
                    .map(|shop| format!("work:月末:{}", shop.name)),
            );
        }
        folds
    }

    fn known_folds(&self) -> HashSet<String> {
        let mut valid: HashSet<String> = self.available_work_folds().into_iter().collect();
        valid.extend(shop::SHOPS.iter().map(|&s| s.to_owned()));
        valid.extend(self.shown.shops.iter().map(|s| s.name.clone()));
        valid.extend(SETTINGS_FOLDS.iter().map(|&s| s.to_owned()));
        valid
    }

    fn folds_json(&self) -> Value {
        let mut opened: Vec<&str> = self.opened.iter().map(String::as_str).collect();
        opened.sort_unstable();
        let opened_work: Vec<&str> = opened
            .iter()
            .copied()
            .filter(|k| k.starts_with("work:"))
            .collect();
        let opened_shops: Vec<&str> = opened
            .iter()
            .copied()
            .filter(|k| shop::SHOPS.contains(k) || self.shown.shops.iter().any(|s| s.name == *k))
            .collect();
        let available_shops: Vec<&str> = self.shown.shops.iter().map(|s| s.name.as_str()).collect();
        json!({
            "opened": opened,
            "opened_shops": opened_shops,
            "opened_work": opened_work,
            "available_shops": available_shops,
            "available_work": self.available_work_folds(),
            "followed": self.followed,
        })
    }

    fn students_sort_json(&self) -> Value {
        json!({
            "column": self.sort_by.id(),
            "column_label": self.sort_by.label(),
            "direction": self.sort_dir.id(),
        })
    }

    fn status_json(&self) -> Value {
        let (kind, detail) = status_label(&self.live.status);
        let badge = view::status_view(
            &self.live.status,
            self.live.place,
            &self.live.phone,
            &self.live.cast,
        );
        let screen = match &self.live.status {
            Status::Reading { list, .. } => screen_json(&self.live.status, Some(*list)),
            _ => screen_json(&self.live.status, None),
        };
        let paused = self.core.is_paused() || matches!(self.live.status, Status::Paused);
        json!({
            "kind": kind,
            "label": badge.label,
            "detail": detail,
            "paused": paused,
            "screen": screen,
            "place": place_json(self.live.place),
            "phone": phone_json(&self.live.phone),
            "cast": cast_json(&self.live.cast),
        })
    }

    fn settings_json(&self, cx: &gpui::App) -> Value {
        let effective_theme = if Theme::get(cx).dark { "dark" } else { "light" };
        json!({
            "theme": theme_to_str(self.settings.theme),
            "effective_theme": effective_theme,
            "follow_work": self.settings.work_follow,
            "overlay": self.settings.overlay,
            "overlay_supported": self.overlay_shown,
            "cursor": cursor_to_str(self.settings.cursor),
            "cursor_supported": self.cursor_shown,
            "feed": feed_to_str(self.feed()),
            "settings_path": self.core.places.settings.display().to_string(),
            "state_path": self.core.places.state.display().to_string(),
            "exports_dir": self.core.places.exports.display().to_string(),
        })
    }

    fn available_actions_json(&self) -> Value {
        let paused = self.core.is_paused() || matches!(self.live.status, Status::Paused);
        let has_targets = !self.shown.targets.is_empty();
        let has_reservable = !self.shown.hard.is_empty()
            || self
                .shown
                .month_end
                .iter()
                .any(|s| s.read_at.is_some() && !s.cards.is_empty());
        let can_export = !self.nothing_read();
        let action = |tool: &str, enabled: bool, reason: Option<&str>, description: &str| {
            json!({
                "tool": tool,
                "enabled": enabled,
                "reason": reason,
                "description": description,
            })
        };
        json!([
            action(
                "get_data",
                true,
                None,
                "集計・計算データ（summary / items / equipment / students / shops / plan / work）をセクション単位で取得する",
            ),
            action(
                "navigate",
                true,
                None,
                "タブ・サブタブ・設定画面の開閉・検索語・生徒ソート列と方向・アコーディオン開閉を切り替える",
            ),
            action(
                "set_paused",
                true,
                None,
                if paused {
                    "画面読み取りを再開する（paused: false）"
                } else {
                    "画面読み取りを一時停止する（paused: true）"
                },
            ),
            action(
                "set_target",
                true,
                None,
                "生徒の育成対象追加・目標変更・解除を行い、育成計画と画面へ即時反映する",
            ),
            action(
                "reload_plan",
                has_targets,
                (!has_targets).then_some("育成対象の生徒が設定されていません"),
                "最新の生徒読み取り結果から育成計画の基準を再読込する",
            ),
            action(
                "set_reserved",
                has_reservable,
                (!has_reservable)
                    .then_some("予約できる任務 Hard または月末ショップのカードがありません"),
                "月末ショップおよび任務 Hard の予約 ON/OFF を切り替える",
            ),
            action(
                "set_setting",
                true,
                None,
                "テーマ・お仕事自動開閉・マウスカーソル・配信方法などの設定を変更して保存・即時反映する",
            ),
            action(
                "export",
                can_export,
                (!can_export).then_some("まだ何も読み取っていないためエクスポートできません"),
                "現在の読み取りデータを YAML ファイルへエクスポートする",
            ),
            action(
                "list_saved",
                true,
                None,
                "保存済みエクスポートファイルの一覧を取得する",
            ),
        ])
    }

    fn app_state_json(&mut self, cx: &mut Context<Self>) -> Value {
        self.sync_from_core();
        let exported = self.exported.as_ref().map(|res| match res {
            Ok(path) => json!({ "ok": true, "path": path }),
            Err(error) => json!({ "ok": false, "error": error }),
        });
        json!({
            "window_open": true,
            "page": self.page_json(),
            "folds": self.folds_json(),
            "search": {
                "query": self.query.read(cx).text(),
            },
            "students_sort": self.students_sort_json(),
            "status": self.status_json(),
            "settings": self.settings_json(cx),
            "counts": {
                "items": self.shown.items.len(),
                "equipment": self.shown.equipment.len(),
                "shops": self.shown.shops.len(),
                "students": self.shown.students.len(),
                "targets": self.shown.targets.len(),
                "reserved": self.shown.reserved.len(),
                "credits": self.shown.credits,
                "plan_version": self.shown.plan_version,
                "plan_behind": self.shown.plan_behind.is_some(),
            },
            "ui_feedback": {
                "keep_error": self.shown.keep_error,
                "restore_error": self.restore_error,
                "restoring": self.restoring,
                "exported": exported,
                "toast": self.toast.as_ref().map(AsRef::as_ref),
                "update_state": self.update.as_ref().map(update_state_json),
            },
            "available_actions": self.available_actions_json(),
        })
    }

    fn mcp_get_data(&mut self, args: &GetDataArgs) -> Value {
        self.sync_from_core();
        // Zero-copy read through `Arc<Snapshot>` without cloning unused tables.
        let snapshot = Arc::clone(&self.shown);
        match args.section {
            DataSection::Summary => build_data_summary(&snapshot),
            DataSection::Items => build_data_items(&snapshot, args),
            DataSection::Equipment => build_data_equipment(&snapshot, args),
            DataSection::Students => {
                build_data_students(&snapshot, args, self.sort_by, self.sort_dir)
            }
            DataSection::Shops => build_data_shops(&snapshot, args),
            DataSection::Plan => build_data_plan(&snapshot, args),
            DataSection::Work => build_data_work(&snapshot, args),
        }
    }

    fn mcp_navigate(&mut self, args: NavigateArgs, cx: &mut Context<Self>) -> Result<Value, Value> {
        self.sync_from_core();

        // Validate fold key and sub_tab against live state before mutating anything.
        if let Some(fold) = &args.fold {
            let valid = self.known_folds();
            if !valid.contains(&fold.key) {
                return Err(error_json(
                    "invalid_fold",
                    format!("不明なアコーディオンキーです: \"{}\"", fold.key),
                ));
            }
        }
        let target_tab = args.tab.unwrap_or(self.tab);
        if let Some(SubTabSpec::All) = args.sub_tab
            && !matches!(target_tab, Tab::Items | Tab::Equipment)
        {
            return Err(error_json(
                "invalid_arguments",
                "sub_tab \"all\" は \"items\" または \"equipment\" タブでのみ指定できます",
            ));
        }

        let mut page_changed = false;
        if let Some(tab) = args.tab {
            self.tab = tab;
            page_changed = true;
        }
        if let Some(sub) = args.sub_tab {
            match sub {
                SubTabSpec::Items(s) => {
                    self.tab = Tab::Items;
                    self.items_sub = s;
                }
                SubTabSpec::Equipment(s) => {
                    self.tab = Tab::Equipment;
                    self.equipment_sub = s;
                }
                SubTabSpec::All => match self.tab {
                    Tab::Items => self.items_sub = items::Sub::All,
                    Tab::Equipment => self.equipment_sub = equipment::Sub::All,
                    _ => {}
                },
            }
            page_changed = true;
        }
        if let Some(open) = args.settings_open {
            self.settings_open = open;
            page_changed = true;
        } else if args.tab.is_some() || args.sub_tab.is_some() {
            self.settings_open = false;
        }

        if page_changed {
            self.restoring = None;
            self.restore_error = None;
            self.star_menu = None;
        }

        if let Some(query) = args.search {
            let input = self.query.clone();
            input.update(cx, |field, cx| field.set_text(&query, cx));
        }
        if let Some(col) = args.sort_by {
            self.sort_by = col;
        }
        if let Some(dir) = args.sort_dir {
            self.sort_dir = dir;
        }
        if let Some(fold) = args.fold {
            match fold.open {
                Some(true) => {
                    self.opened.insert(fold.key);
                }
                Some(false) => {
                    self.opened.remove(&fold.key);
                }
                None => {
                    if !self.opened.remove(&fold.key) {
                        self.opened.insert(fold.key);
                    }
                }
            }
        }

        cx.notify();
        Ok(json!({
            "page": self.page_json(),
            "search": { "query": self.query.read(cx).text() },
            "students_sort": self.students_sort_json(),
            "folds": self.folds_json(),
        }))
    }

    fn mcp_set_paused(&mut self, paused: bool, cx: &mut Context<Self>) -> Value {
        self.core.set_paused(paused);
        self.sync_from_core();
        cx.notify();
        json!({
            "paused": paused,
            "status": self.status_json(),
        })
    }

    fn mcp_set_target(
        &mut self,
        args: &SetTargetArgs,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        self.sync_from_core();
        let (id, name) = resolve_student(self.core.recognizer().students(), &args.student)?;
        let next = match args.action {
            TargetAction::Remove => None,
            TargetAction::Set(patch) => {
                let base = self
                    .shown
                    .targets
                    .iter()
                    .find(|t| t.id == id)
                    .map_or_else(Target::default, |t| t.target);
                Some(patch.apply(base))
            }
        };
        let saved = self.core.set_target(id, next);
        self.sync_from_core();
        self.star_menu = None;
        cx.notify();
        if let Err(err) = saved {
            return Err(error_json(
                "save_failed",
                format!("育成対象を保存できませんでした: {err}"),
            ));
        }
        Ok(json!({
            "student": { "id": id, "name": name },
            "marked": next.is_some(),
            "target": next,
            "targets_count": self.shown.targets.len(),
        }))
    }

    fn mcp_reload_plan(&mut self, cx: &mut Context<Self>) -> Value {
        self.core.reload_plan();
        self.sync_from_core();
        cx.notify();
        json!({
            "plan_version": self.shown.plan_version,
            "targets_count": self.shown.targets.len(),
            "plan_behind": self.shown.plan_behind,
        })
    }

    fn resolve_reserve_key(&self, args: &SetReservedArgs) -> Result<Reserve, Value> {
        if args.shop == work::HARD {
            let coin = match args.coin.as_deref() {
                None | Some(work::AP) => work::AP.to_owned(),
                Some(other) => {
                    return Err(error_json(
                        "invalid_reserve_key",
                        format!(
                            "任務 Hard の coin は \"{}\" を指定してください（指定: \"{other}\"）",
                            work::AP
                        ),
                    ));
                }
            };
            let key = Reserve {
                shop: work::HARD.to_owned(),
                id: args.id,
                coin,
            };
            if self.shown.hard.iter().any(|c| c.id == args.id)
                || (!args.reserved && self.shown.reserved.contains(&key))
            {
                return Ok(key);
            }
            return Err(error_json(
                "invalid_reserve_key",
                format!("任務 Hard に ID {} のカードはありません", args.id),
            ));
        }

        let Some(plan_shop) = self.shown.month_end.iter().find(|s| s.name == args.shop) else {
            return Err(error_json(
                "invalid_reserve_key",
                format!("不明な予約対象ショップです: \"{}\"", args.shop),
            ));
        };

        if let Some(coin) = &args.coin {
            let key = Reserve {
                shop: plan_shop.name.clone(),
                id: args.id,
                coin: coin.clone(),
            };
            let matches_card = plan_shop.cards.iter().any(|card| {
                card.id == args.id
                    && plan_shop
                        .coins
                        .get(card.coin)
                        .is_some_and(|c| c.name == *coin)
            });
            if matches_card || (!args.reserved && self.shown.reserved.contains(&key)) {
                return Ok(key);
            }
            if plan_shop.read_at.is_none() {
                return Err(error_json(
                    "shop_not_read",
                    format!("ショップ「{}」はまだ読み取られていません", plan_shop.name),
                ));
            }
            return Err(error_json(
                "invalid_reserve_key",
                format!(
                    "ショップ「{}」に (id: {}, coin: \"{}\") のカードはありません",
                    plan_shop.name, args.id, coin
                ),
            ));
        }

        if plan_shop.read_at.is_none() {
            if !args.reserved {
                let existing: Vec<&Reserve> = self
                    .shown
                    .reserved
                    .iter()
                    .filter(|r| r.shop == plan_shop.name && r.id == args.id)
                    .collect();
                if let [only] = existing.as_slice() {
                    return Ok((*only).clone());
                }
            }
            return Err(error_json(
                "shop_not_read",
                format!("ショップ「{}」はまだ読み取られていません", plan_shop.name),
            ));
        }

        let matching_coins: Vec<&str> = plan_shop
            .cards
            .iter()
            .filter(|c| c.id == args.id)
            .filter_map(|c| plan_shop.coins.get(c.coin).map(|coin| coin.name.as_str()))
            .collect();
        match matching_coins.as_slice() {
            [coin] => Ok(Reserve {
                shop: plan_shop.name.clone(),
                id: args.id,
                coin: (*coin).to_owned(),
            }),
            [] => Err(error_json(
                "invalid_reserve_key",
                format!(
                    "ショップ「{}」に ID {} のカードはありません",
                    plan_shop.name, args.id
                ),
            )),
            many => Err(json!({
                "error": "ambiguous_reserve_key",
                "message": format!(
                    "ショップ「{}」の ID {} は複数コインで販売されています。coin を指定してください",
                    plan_shop.name, args.id
                ),
                "coins": many,
            })),
        }
    }

    fn mcp_set_reserved(
        &mut self,
        args: &SetReservedArgs,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        self.sync_from_core();
        let key = self.resolve_reserve_key(args)?;
        let saved = self.core.set_reserved(key.clone(), args.reserved);
        self.sync_from_core();
        cx.notify();
        if let Err(err) = saved {
            return Err(error_json(
                "save_failed",
                format!("予約状態を保存できませんでした: {err}"),
            ));
        }
        Ok(json!({
            "reserve": key,
            "reserved": args.reserved,
            "reserved_count": self.shown.reserved.len(),
        }))
    }

    fn mcp_set_setting(
        &mut self,
        args: SetSettingArgs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, Value> {
        if args.overlay.is_some() && !self.overlay_shown {
            return Err(error_json(
                "unsupported_setting",
                "この環境ではゲーム画面のオーバーレイは利用できません",
            ));
        }
        if args.cursor.is_some() && !self.cursor_shown {
            return Err(error_json(
                "unsupported_setting",
                "この環境ではマウスカーソル変更は利用できません",
            ));
        }

        let previous = self.settings.clone();
        if let Some(theme) = args.theme {
            self.settings.theme = theme;
        }
        if let Some(follow) = args.follow_work {
            self.settings.work_follow = follow;
        }
        if let Some(overlay) = args.overlay {
            self.settings.overlay = overlay;
        }
        if let Some(cursor) = args.cursor {
            self.settings.cursor = cursor;
        }
        if let Some(feed) = args.feed {
            self.settings.feed = Some(feed);
        }

        if let Err(err) = self.settings.save(&self.core.places.settings) {
            self.settings = previous;
            return Err(error_json(
                "save_failed",
                format!("設定を保存できませんでした: {err}"),
            ));
        }

        if args.theme.is_some() {
            self.apply_theme(window, cx);
        }
        if let Some(overlay) = args.overlay {
            self.overlay_shown = self.core.set_overlay(overlay);
        }
        if let Some(cursor) = args.cursor {
            self.cursor_shown = self.core.set_cursor(cursor.palette());
        }
        if let Some(feed) = args.feed {
            self.apply_feed(feed);
        }
        cx.notify();

        Ok(json!({
            "settings": self.settings_json(cx),
        }))
    }

    fn mcp_export(&mut self, cx: &mut Context<Self>) -> Result<Value, Value> {
        self.sync_from_core();
        if self.nothing_read() {
            return Err(error_json(
                "nothing_to_export",
                "まだ何も読み取っていないためエクスポートできません",
            ));
        }
        let outcome = self.core.export();
        self.exported = Some(outcome.clone());
        cx.notify();
        match outcome {
            Ok(path) => Ok(json!({ "path": path })),
            Err(err) => Err(error_json(
                "export_failed",
                format!("エクスポートに失敗しました: {err}"),
            )),
        }
    }

    fn mcp_list_saved(&self) -> Value {
        let files = self.core.saved();
        json!({
            "dir": self.core.places.exports.display().to_string(),
            "count": files.len(),
            "files": files,
        })
    }
}

/// Parsed outcome of a `UiTools` call before dispatching across `UiBridge`.
enum ParsedCall {
    Immediate(ToolOutput),
    Dispatch(UiCommand),
}

/// MCP `ToolProvider` exposing Aoi's running UI state, computed data, and live control commands.
pub struct UiTools {
    bridge: UiBridge,
}

impl UiTools {
    pub fn new(bridge: UiBridge) -> Self {
        Self { bridge }
    }

    fn dispatch(&self, command: UiCommand) -> ToolOutput {
        match self.bridge.execute(command) {
            Ok(value) => ToolOutput::json(&value),
            Err(error) => ToolOutput::error_json(&error),
        }
    }

    fn parse_call(name: &str, arguments: &Map<String, Value>) -> Option<ParsedCall> {
        match name {
            "get_app_state" => Some(ParsedCall::Dispatch(UiCommand::GetAppState)),
            "get_data" => Some(match parse_get_data_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::GetData(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(&err)),
            }),
            "navigate" => Some(match parse_navigate_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::Navigate(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(&err)),
            }),
            "set_paused" => Some(match arguments.get("paused").and_then(Value::as_bool) {
                Some(paused) => ParsedCall::Dispatch(UiCommand::SetPaused { paused }),
                None => ParsedCall::Immediate(ToolOutput::error_json(&error_json(
                    "invalid_arguments",
                    "paused は真偽値（true / false）で指定してください",
                ))),
            }),
            "set_target" => Some(match parse_set_target_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::SetTarget(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(&err)),
            }),
            "reload_plan" => Some(ParsedCall::Dispatch(UiCommand::ReloadPlan)),
            "set_reserved" => Some(match parse_set_reserved_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::SetReserved(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(&err)),
            }),
            "set_setting" => Some(match parse_set_setting_args(arguments) {
                Ok(parsed) => ParsedCall::Dispatch(UiCommand::SetSetting(parsed)),
                Err(err) => ParsedCall::Immediate(ToolOutput::error_json(&err)),
            }),
            "export" => Some(ParsedCall::Dispatch(UiCommand::Export)),
            "list_saved" => Some(ParsedCall::Dispatch(UiCommand::ListSaved)),
            _ => None,
        }
    }
}

impl ToolProvider for UiTools {
    fn list_tools(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "get_app_state",
                "description": "実行中の Aoi ウィンドウの現在画面（タブ・サブタブ・設定開閉）、展開中のアコーディオン、検索語、生徒ソート列と方向、status/paused/place/phone/cast、エラー・トースト・設定値、および現在実行可能な操作一覧（available_actions）を構造化 JSON で返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "get_data",
                "description": "Aoi が保持・計算している集計データをセクション単位（summary / items / equipment / students / shops / plan / work）で取得する。フィルタ・サブセクション・件数上限を指定して必要な範囲だけ軽量に取得できる。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "section": {
                            "type": "string",
                            "enum": ["summary", "items", "equipment", "students", "shops", "plan", "work"],
                            "description": "取得するデータセクション",
                        },
                        "query": {
                            "type": "string",
                            "description": "名前検索フィルタ（items / equipment / students / shops で有効）",
                        },
                        "shop": {
                            "type": "string",
                            "description": "ショップ名での絞り込み（shops および work の month_end で有効）",
                        },
                        "part": {
                            "type": "string",
                            "enum": ["all", "farm", "schools", "commissions", "bounties", "schedule", "month_end", "hard"],
                            "description": "section=\"work\" 時の取得サブセクション（既定 \"all\"）",
                        },
                        "only_targeted": {
                            "type": "boolean",
                            "description": "section=\"students\" 時、育成対象に設定済みの生徒のみ返す",
                        },
                        "only_eleph": {
                            "type": "boolean",
                            "description": "section=\"items\" 時、神名文字のみ返す",
                        },
                        "only_reserved": {
                            "type": "boolean",
                            "description": "section=\"work\" 時、予約中のカードのみ返す",
                        },
                        "only_short": {
                            "type": "boolean",
                            "description": "section=\"plan\" 時、不足している素材のみ返す",
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "一覧の最大返却件数（total と returned を併せて返す）",
                        },
                    },
                    "required": ["section"],
                },
            }),
            json!({
                "name": "navigate",
                "description": "実行中の Aoi ウィンドウのタブ・サブタブ・設定画面の開閉・検索語・生徒ソート列と昇降順・ショップ/お仕事アコーディオンの開閉を切り替えて即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tab": {
                            "type": "string",
                            "enum": ["items", "equipment", "shops", "students", "plan", "work"],
                            "description": "切り替えるタブ",
                        },
                        "sub_tab": {
                            "type": "string",
                            "enum": ["all", "skills", "ooparts", "currency", "blueprints", "enhancements"],
                            "description": "アイテム/装備タブのサブタブ（固有サブタブ指定時は対応タブへ自動切替）",
                        },
                        "settings_open": {
                            "type": "boolean",
                            "description": "設定画面を開く（true）または閉じる（false）",
                        },
                        "search": {
                            "type": "string",
                            "description": "検索欄へ設定する文字列",
                        },
                        "sort_by": {
                            "type": "string",
                            "enum": ["level", "star", "skills", "equipment", "gear", "ability", "bond"],
                            "description": "生徒タブのソート列",
                        },
                        "sort_dir": {
                            "type": "string",
                            "enum": ["desc", "asc"],
                            "description": "生徒タブのソート方向（既定 \"desc\"）",
                        },
                        "fold": {
                            "oneOf": [
                                {
                                    "type": "object",
                                    "properties": {
                                        "key": { "type": "string", "description": "開閉するアコーディオンキー（例: \"work:任務\", \"work:任務 Hard\", \"work:月末:総力戦\", \"総力戦\"）" },
                                        "open": { "type": "boolean", "description": "true で展開、false で折り畳み（省略時はトグル）" },
                                    },
                                    "required": ["key"],
                                },
                                {
                                    "type": "string",
                                    "description": "トグルするアコーディオンキー",
                                },
                            ],
                        },
                    },
                },
            }),
            json!({
                "name": "set_paused",
                "description": "ブルーアーカイブ画面の読み取りを一時停止（true）または再開（false）し、ウィンドウとライブ状態へ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "paused": {
                            "type": "boolean",
                            "description": "true で一時停止、false で再開",
                        },
                    },
                    "required": ["paused"],
                },
            }),
            json!({
                "name": "set_target",
                "description": "生徒の育成対象を追加・目標変更・解除し、育成計画を再計算して実行中ウィンドウへ即時反映・保存する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "student": {
                            "type": ["integer", "string"],
                            "description": "生徒の SchaleDB ID（例: 10005）または名前（例: \"ホシノ\"）",
                        },
                        "target": {
                            "type": ["object", "null"],
                            "description": "目標値（省略時は既定値または既存値を維持、null で育成対象解除）。指定した項目のみ部分更新する。",
                            "properties": {
                                "level": { "type": "integer", "minimum": 1, "maximum": 90 },
                                "skills": {
                                    "type": "array",
                                    "minItems": 4,
                                    "maxItems": 4,
                                    "items": { "type": "integer", "minimum": 1, "maximum": 10 },
                                    "description": "[EX(1〜5), N(1〜10), P(1〜10), S(1〜10)]",
                                },
                                "equipment": {
                                    "type": "array",
                                    "minItems": 3,
                                    "maxItems": 3,
                                    "items": { "type": "integer", "minimum": 1, "maximum": 10 },
                                    "description": "[装備1, 装備2, 装備3] のティア（各 1〜10）",
                                },
                                "star": {
                                    "type": ["integer", "null"],
                                    "minimum": 1,
                                    "maximum": 8,
                                    "description": "目標星数（1〜5: ★1〜★5、6〜8: 固有2〜固有4、null で現状維持）",
                                },
                            },
                        },
                        "remove": {
                            "type": "boolean",
                            "description": "true で育成対象から解除する",
                        },
                    },
                    "required": ["student"],
                },
            }),
            json!({
                "name": "reload_plan",
                "description": "最新の生徒読み取り結果で育成計画の基準（ground）を再読込し、必要素材と不足分を再計算して画面へ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "set_reserved",
                "description": "月末ショップまたは任務 Hard のカードの予約 ON/OFF を切り替え、保存・再計算して実行中ウィンドウへ即時反映する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "shop": {
                            "type": "string",
                            "description": "対象ショップ名（\"任務 Hard\" / \"hard\" または月末ショップ名: \"総力戦\" / \"大決戦\" / \"合同火力演習\" / \"指名手配\" / \"熟達証書\"）",
                        },
                        "id": {
                            "type": "integer",
                            "description": "カードのアイテム ID（任務 Hard は生徒の神名文字 ID）",
                        },
                        "coin": {
                            "type": "string",
                            "description": "支払いコイン名（任務 Hard は省略時 \"AP\"、月末ショップは複数コイン出品時に必須）",
                        },
                        "reserved": {
                            "type": "boolean",
                            "description": "true で予約 ON、false で予約 OFF",
                        },
                    },
                    "required": ["shop", "id", "reserved"],
                },
            }),
            json!({
                "name": "set_setting",
                "description": "テーマ（system/light/dark）・お仕事自動開閉（follow_work）・ゲーム画面のオーバーレイ（overlay）・マウスカーソル強調（cursor）・配信方法（feed）を変更し、設定ファイルへ保存して実行中ウィンドウへ即時反映する（保存失敗時はロールバック）。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "theme": {
                            "type": "string",
                            "enum": ["system", "light", "dark"],
                            "description": "ウィンドウのテーマ",
                        },
                        "follow_work": {
                            "type": "boolean",
                            "description": "お仕事タブのゲーム画面連動自動開閉",
                        },
                        "overlay": {
                            "type": "boolean",
                            "description": "PC 版ゲームウィンドウ上の透明オーバーレイ表示（Windows のみ）",
                        },
                        "cursor": {
                            "type": "string",
                            "enum": ["none", "blue", "red", "green"],
                            "description": "マウスカーソル強調色（Windows のみ）",
                        },
                        "feed": {
                            "type": "string",
                            "enum": ["window", "phone", "cast"],
                            "description": "画面の取り込み元",
                        },
                    },
                },
            }),
            json!({
                "name": "export",
                "description": "現在の読み取り結果をタイムスタンプ付き YAML ファイルへエクスポートし、保存先パスを返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
            json!({
                "name": "list_saved",
                "description": "エクスポート済みファイル（aoi-*.yaml）の一覧を新しい順で返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                },
            }),
        ]
    }

    fn call_tool(&self, name: &str, arguments: &Map<String, Value>) -> Option<ToolOutput> {
        match Self::parse_call(name, arguments)? {
            ParsedCall::Immediate(output) => Some(output),
            ParsedCall::Dispatch(command) => Some(self.dispatch(command)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        path::PathBuf,
        sync::{
            Arc, OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    use futures::{StreamExt as _, channel::mpsc};
    use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
    use serde_json::{Map, Value, json};

    use super::{ParsedCall, UiBridge, UiCommand, UiRequest, UiTools};
    use crate::{
        List, Recognizer,
        app::{Core, Places},
        http_mcp::{LiveTools, McpRouter, PortConfig, ToolOutput, ToolProvider, start},
        keep::Kept,
        live::LiveState,
        quantity::Count,
        settings::{CursorChoice, Settings, ThemeChoice},
        shop::{Offer, Shelf},
        strategy::Reserve,
        student::{Gear, Training, Weapon},
        ui::{Aoi, Tab, bind_keys, equipment, items, students, theme::Theme},
        work,
    };

    fn test_recognizer() -> Arc<Recognizer> {
        static RECOGNIZER: OnceLock<Arc<Recognizer>> = OnceLock::new();
        RECOGNIZER
            .get_or_init(|| Arc::new(Recognizer::embedded().expect("embedded recognizer loads")))
            .clone()
    }

    fn test_places(tag: &str) -> (PathBuf, Places) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aoi-ui-mcp-test-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let places = Places {
            state: dir.join("state.json"),
            latest: dir.join("Aoi").join("aoi.yaml"),
            settings: dir.join("settings.json"),
            exports: dir.join("Aoi"),
        };
        (dir, places)
    }

    fn post_json_rpc(addr: SocketAddr, body: &Value) -> Value {
        let payload = body.to_string();
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            addr.port(),
            payload.len(),
            payload
        );
        let mut stream = TcpStream::connect(addr).expect("connect to local HTTP MCP server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        stream.write_all(req.as_bytes()).expect("write request");
        stream.flush().expect("flush request");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).expect("read response");
        let (_, body) = raw
            .split_once("\r\n\r\n")
            .expect("HTTP response header/body split");
        serde_json::from_str(body).expect("valid JSON-RPC response")
    }

    fn call_direct(tools: &UiTools, name: &str, args: &Value) -> (bool, Value) {
        let map = args.as_object().cloned().unwrap_or_default();
        let output = tools.call_tool(name, &map).expect("known tool");
        let text = output.content[0]["text"].as_str().expect("text content");
        (output.is_error, serde_json::from_str(text).expect("json"))
    }

    /// Executes a `UiTools` call deterministically on the GPUI test thread through the exact
    /// `UiTools::parse_call` -> `UiBridge::send_command` -> `window.spawn` -> `Aoi` pipeline.
    fn gpui_call_tool(
        vcx: &mut VisualTestContext,
        bridge: &UiBridge,
        name: &str,
        arguments: &Value,
    ) -> (bool, Value) {
        let map = arguments.as_object().cloned().unwrap_or_else(Map::new);
        let output = match UiTools::parse_call(name, &map).expect("known UI tool") {
            ParsedCall::Immediate(output) => output,
            ParsedCall::Dispatch(command) => match bridge.send_command(command) {
                Ok(reply_rx) => {
                    vcx.run_until_parked();
                    match bridge.recv_reply(&reply_rx) {
                        Ok(value) => ToolOutput::json(&value),
                        Err(error) => ToolOutput::error_json(&error),
                    }
                }
                Err(error) => ToolOutput::error_json(&error),
            },
        };
        let text = output.content[0]["text"]
            .as_str()
            .expect("JSON text content");
        (
            output.is_error,
            serde_json::from_str(text).expect("tool JSON"),
        )
    }

    fn open_with_ui_bridge<'a>(
        cx: &'a mut TestAppContext,
        tag: &str,
        kept: &Kept,
    ) -> (
        Entity<Aoi>,
        Arc<Core>,
        UiBridge,
        PathBuf,
        &'a mut VisualTestContext,
    ) {
        cx.update(|cx| {
            cx.set_global(Theme::sumi());
            bind_keys(cx);
        });
        let (dir, places) = test_places(tag);
        let (changed, changes) = mpsc::unbounded();
        let core = Arc::new(Core::new(
            test_recognizer(),
            places,
            kept,
            None,
            changed,
            false,
        ));
        let (bridge, receiver) = UiBridge::new();
        let shown = core.clone();
        let mut rx_slot = Some(receiver);
        let (aoi, vcx) = cx.add_window_view(move |window, cx| {
            let mut view = Aoi::new(shown, changes, Settings::default(), window, cx);
            if let Some(rx) = rx_slot.take() {
                view.attach_ui_bridge(rx, window, cx);
            }
            view
        });
        vcx.simulate_resize(size(px(720.), px(820.)));
        vcx.run_until_parked();
        (aoi, core, bridge, dir, vcx)
    }

    fn sample_training(level: u8, rarity: u8, bond: u8, weapon_stars: Option<u8>) -> Training {
        Training {
            level: Some(level),
            rarity: Some(rarity),
            bond: Some(bond),
            skills: [Some(3), Some(4), Some(4), Some(4)],
            weapon: Some(weapon_stars.map(|stars| Weapon { level: 50, stars })),
            equipment: [Some(Gear { tier: 7 }); 3],
            gear: Some(0),
            ability: [Some(0); 3],
        }
    }

    fn populated_kept() -> Kept {
        let recognizer = test_recognizer();
        let mut kept = Kept {
            credits: Some(12_345_678),
            ..Kept::default()
        };

        // Add several real catalog items (including an eleph and a report) + equipment.
        for entry in recognizer.catalog(List::Items).entries().iter().take(5) {
            kept.items.insert(entry.id, Count::Exact(42));
        }
        if let Some(eleph) = recognizer
            .catalog(List::Items)
            .entries()
            .iter()
            .find(|e| e.category == "SecretStone")
        {
            kept.items.insert(eleph.id, Count::Exact(120));
        }
        for entry in recognizer.catalog(List::Equipment).entries().iter().take(5) {
            kept.equipment.insert(entry.id, Count::Exact(25));
        }

        // Add 3 real students with distinct levels and bonds for sort/plan tests.
        let roster = recognizer.students();
        let hoshino_id = roster
            .iter()
            .find(|(_, n)| n == "ホシノ")
            .map(|(id, _)| *id)
            .expect("ホシノ in roster");
        let shiroko_id = roster
            .iter()
            .find(|(_, n)| n == "シロコ")
            .map(|(id, _)| *id)
            .expect("シロコ in roster");
        let aru_id = roster
            .iter()
            .find(|(_, n)| n == "アル")
            .map(|(id, _)| *id)
            .expect("アル in roster");
        kept.students
            .insert(hoshino_id, sample_training(80, 5, 34, Some(2)));
        kept.students
            .insert(shiroko_id, sample_training(90, 5, 20, Some(3)));
        kept.students
            .insert(aru_id, sample_training(70, 3, 50, None));

        // Add a read 総力戦 shop with a valid planned good (e.g., an eleph sold in 総力戦).
        let raid_good_id = recognizer
            .shop_goods()
            .iter()
            .find(|g| {
                recognizer
                    .month_end(
                        &recognizer.shop_rows(
                            &std::collections::BTreeMap::from([(
                                "総力戦".to_owned(),
                                Shelf {
                                    read_at: "2026-12-01 12:00:00".to_owned(),
                                    offers: vec![Offer {
                                        id: g.id,
                                        coin: 0,
                                        left: 5,
                                        price: None,
                                    }],
                                    held: vec![Some(1000), Some(200)],
                                },
                            )]),
                            &std::collections::HashMap::new(),
                        ),
                        &[],
                        |_| None,
                        &std::collections::BTreeSet::new(),
                    )
                    .iter()
                    .any(|s| s.name == "総力戦" && !s.cards.is_empty())
            })
            .map(|g| g.id)
            .expect("at least one planned 総力戦 good");
        kept.shops.insert(
            "総力戦".to_owned(),
            Shelf {
                read_at: "2026-12-01 12:00:00".to_owned(),
                offers: vec![Offer {
                    id: raid_good_id,
                    coin: 0,
                    left: 5,
                    price: None,
                }],
                held: vec![Some(1000), Some(200)],
            },
        );
        kept
    }

    #[test]
    fn ui_bridge_returns_unavailable_when_disconnected_or_closed_and_times_out_when_stalled() {
        let disconnected = UiBridge::disconnected();
        let err = disconnected
            .execute(UiCommand::GetAppState)
            .expect_err("disconnected bridge returns error");
        assert_eq!(
            err["error"], "ui_unavailable",
            "disconnected bridge error code"
        );

        let (bridge, receiver) = UiBridge::new();
        drop(receiver);
        let err = bridge
            .execute(UiCommand::GetAppState)
            .expect_err("dropped receiver returns error");
        assert_eq!(
            err["error"], "ui_unavailable",
            "dropped receiver error code"
        );

        let (bridge, _receiver) = UiBridge::new();
        bridge.close();
        let err = bridge
            .execute(UiCommand::GetAppState)
            .expect_err("closed bridge returns error");
        assert_eq!(err["error"], "ui_unavailable", "closed bridge error code");

        let (bridge, _stalled_receiver) = UiBridge::new();
        let fast = bridge.with_timeout(Duration::from_millis(50));
        let err = fast
            .execute(UiCommand::GetAppState)
            .expect_err("stalled receiver times out");
        assert_eq!(err["error"], "ui_timeout", "stalled receiver timeout code");
    }

    #[test]
    fn ui_tools_lists_expected_tools_and_rejects_invalid_arguments() {
        let tools = UiTools::new(UiBridge::disconnected());
        let listed = tools.list_tools();
        let names: Vec<&str> = listed
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name string"))
            .collect();
        for expected in [
            "get_app_state",
            "get_data",
            "navigate",
            "set_paused",
            "set_target",
            "reload_plan",
            "set_reserved",
            "set_setting",
            "export",
            "list_saved",
        ] {
            assert!(
                names.contains(&expected),
                "missing expected tool {expected}"
            );
        }

        // get_data validation.
        for (bad, code) in [
            (json!({}), "invalid_section"),
            (json!({ "section": "unknown" }), "invalid_section"),
            (
                json!({ "section": "items", "part": "farm" }),
                "invalid_arguments",
            ),
            (json!({ "section": "work", "part": "nope" }), "invalid_part"),
            (
                json!({ "section": "items", "only_targeted": true }),
                "invalid_arguments",
            ),
            (
                json!({ "section": "items", "limit": 0 }),
                "invalid_arguments",
            ),
        ] {
            let (is_err, body) = call_direct(&tools, "get_data", &bad);
            assert!(is_err, "get_data must reject {bad}: {body}");
            assert_eq!(body["error"], code, "get_data error code for {bad}: {body}");
        }

        // navigate validation.
        for bad in [
            json!({}),
            json!({ "tab": "unknown" }),
            json!({ "sub_tab": "unknown" }),
            json!({ "tab": "shops", "sub_tab": "skills" }),
            json!({ "tab": "items", "sub_tab": "blueprints" }),
            json!({ "tab": "equipment", "sub_tab": "ooparts" }),
            json!({ "settings_open": "yes" }),
            json!({ "search": 123 }),
            json!({ "sort_by": "name" }),
            json!({ "sort_dir": "sideways" }),
            json!({ "fold": "" }),
            json!({ "fold": { "key": "work:任務", "open": "yes" } }),
        ] {
            let (is_err, body) = call_direct(&tools, "navigate", &bad);
            assert!(is_err, "navigate must reject {bad}: {body}");
            assert!(
                body["error"].is_string(),
                "navigate error carries code for {bad}: {body}"
            );
        }

        // set_paused validation.
        let (is_err, body) = call_direct(&tools, "set_paused", &json!({ "paused": "true" }));
        assert!(
            is_err && body["error"] == "invalid_arguments",
            "set_paused rejects non-bool: {body}"
        );

        // set_target validation (missing student, out-of-range fields, unknown keys, conflicting remove).
        for (bad, code) in [
            (json!({}), "invalid_student"),
            (json!({ "student": "" }), "invalid_student"),
            (
                json!({ "student": 10005, "target": { "level": 0 } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "level": 91 } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "skills": [6, 10, 10, 10] } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "skills": [5, 10, 10] } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "equipment": [10, 11, 10] } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "star": 0 } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "star": 9 } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "target": { "unknown": 1 } }),
                "invalid_target",
            ),
            (
                json!({ "student": 10005, "remove": true, "target": { "level": 90 } }),
                "invalid_arguments",
            ),
        ] {
            let (is_err, body) = call_direct(&tools, "set_target", &bad);
            assert!(is_err, "set_target must reject {bad}: {body}");
            assert_eq!(
                body["error"], code,
                "set_target error code for {bad}: {body}"
            );
        }

        // set_reserved validation.
        for (bad, code) in [
            (json!({}), "invalid_reserve_key"),
            (
                json!({ "shop": "総力戦", "reserved": true }),
                "invalid_reserve_key",
            ),
            (
                json!({ "shop": "総力戦", "id": 10005, "coin": "", "reserved": true }),
                "invalid_reserve_key",
            ),
            (
                json!({ "shop": "総力戦", "id": 10005, "reserved": "yes" }),
                "invalid_arguments",
            ),
        ] {
            let (is_err, body) = call_direct(&tools, "set_reserved", &bad);
            assert!(is_err, "set_reserved must reject {bad}: {body}");
            assert_eq!(
                body["error"], code,
                "set_reserved error code for {bad}: {body}"
            );
        }

        // set_setting validation.
        for (bad, code) in [
            (json!({}), "invalid_arguments"),
            (json!({ "theme": "sepia" }), "invalid_theme"),
            (json!({ "follow_work": "yes" }), "invalid_arguments"),
            (json!({ "overlay": "yes" }), "invalid_arguments"),
            (json!({ "cursor": "purple" }), "invalid_cursor"),
            (json!({ "feed": "tv" }), "invalid_feed"),
        ] {
            let (is_err, body) = call_direct(&tools, "set_setting", &bad);
            assert!(is_err, "set_setting must reject {bad}: {body}");
            assert_eq!(
                body["error"], code,
                "set_setting error code for {bad}: {body}"
            );
        }
    }

    #[test]
    fn http_mcp_e2e_routes_live_and_ui_tools_over_real_tcp_and_handles_close() {
        let live = LiveState::new();
        let (bridge, mut receiver) = UiBridge::new();
        let router = Arc::new(
            McpRouter::new()
                .with_provider(Arc::new(LiveTools::new(live)))
                .with_provider(Arc::new(UiTools::new(bridge.clone()))),
        );
        let mut server = start(PortConfig::Port(0), router)
            .expect("bind ephemeral port")
            .expect("server handle");
        let addr = server.addr();

        let worker = thread::spawn(move || {
            futures::executor::block_on(async move {
                while let Some(UiRequest { command, reply }) = receiver.rx.next().await {
                    let response = match command {
                        UiCommand::GetAppState => Ok(json!({
                            "window_open": true,
                            "page": { "tab": "items", "settings_open": false },
                        })),
                        UiCommand::Navigate(args) => Ok(json!({
                            "tab": args.tab.map(Tab::id),
                            "settings_open": args.settings_open,
                        })),
                        UiCommand::GetData(args) => Ok(json!({
                            "section": format!("{:?}", args.section),
                        })),
                        _ => Ok(json!({ "ok": true })),
                    };
                    let _ = reply.send(response);
                }
            });
        });

        // tools/list merges LiveTools (2) + UiTools (10) = 12 tools.
        let listed = post_json_rpc(
            addr,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
        );
        let tool_names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            tool_names.len(),
            12,
            "expected 12 total tools: {tool_names:?}"
        );
        for expected in [
            "get_game_state",
            "capture_screenshot",
            "get_app_state",
            "get_data",
            "navigate",
            "set_paused",
            "set_target",
            "reload_plan",
            "set_reserved",
            "set_setting",
            "export",
            "list_saved",
        ] {
            assert!(
                tool_names.contains(&expected),
                "tools/list missing {expected}: {tool_names:?}"
            );
        }

        // Existing LiveTools remain unaffected.
        let game = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_game_state", "arguments": {} },
            }),
        );
        assert_eq!(
            game["result"]["isError"], false,
            "get_game_state succeeds alongside UiTools"
        );

        // UiTools dispatches over real TCP HTTP.
        let app = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "get_app_state", "arguments": {} },
            }),
        );
        assert_eq!(app["result"]["isError"], false, "get_app_state succeeds");
        let app_body: Value = serde_json::from_str(
            app["result"]["content"][0]["text"]
                .as_str()
                .expect("app state text"),
        )
        .expect("app state json");
        assert_eq!(app_body["window_open"], true, "window_open true");

        let nav = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "navigate", "arguments": { "tab": "work" } },
            }),
        );
        assert_eq!(nav["result"]["isError"], false, "navigate succeeds");
        let nav_body: Value = serde_json::from_str(
            nav["result"]["content"][0]["text"]
                .as_str()
                .expect("nav text"),
        )
        .expect("nav json");
        assert_eq!(nav_body["tab"], "work", "navigated tab echoed");

        // Closing the bridge terminates worker cleanly and returns ui_unavailable immediately.
        bridge.close();
        worker.join().expect("worker exited cleanly");
        let closed = post_json_rpc(
            addr,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "get_app_state", "arguments": {} },
            }),
        );
        assert_eq!(
            closed["result"]["isError"], true,
            "closed bridge returns isError: true"
        );
        let closed_body: Value = serde_json::from_str(
            closed["result"]["content"][0]["text"]
                .as_str()
                .expect("closed text"),
        )
        .expect("closed json");
        assert_eq!(
            closed_body["error"], "ui_unavailable",
            "closed bridge returns ui_unavailable"
        );

        server.stop();
    }

    #[gpui::test]
    fn gpui_ui_mcp_navigation_pause_settings_rollback_and_window_close(cx: &mut TestAppContext) {
        let (aoi, core, bridge, dir, vcx) = open_with_ui_bridge(cx, "nav", &Kept::default());

        // Initial app state on empty snapshot.
        let (is_err, state) = gpui_call_tool(vcx, &bridge, "get_app_state", &json!({}));
        assert!(!is_err, "initial get_app_state succeeds: {state}");
        assert_eq!(state["window_open"], true, "window_open is true");
        assert_eq!(state["page"]["tab"], "items", "initial tab is items");
        assert_eq!(
            state["page"]["active_view"], "items.all",
            "initial active_view is items.all"
        );
        assert_eq!(
            state["page"]["settings_open"], false,
            "settings closed initially"
        );
        assert_eq!(
            state["students_sort"]["column"], "level",
            "initial sort column is level"
        );
        assert_eq!(
            state["students_sort"]["direction"], "desc",
            "initial sort direction is desc"
        );
        assert_eq!(state["status"]["paused"], false, "not paused initially");

        let actions = state["available_actions"]
            .as_array()
            .expect("available_actions array");
        let action = |tool: &str| {
            actions
                .iter()
                .find(|a| a["tool"] == tool)
                .unwrap_or_else(|| panic!("missing action {tool}"))
        };
        assert_eq!(
            action("reload_plan")["enabled"],
            false,
            "reload_plan disabled without targets"
        );
        assert_eq!(
            action("export")["enabled"],
            false,
            "export disabled when nothing read"
        );

        // Export fails with structured error when nothing is read yet.
        let (is_err, err) = gpui_call_tool(vcx, &bridge, "export", &json!({}));
        assert!(
            is_err && err["error"] == "nothing_to_export",
            "export rejected when empty: {err}"
        );

        // Navigate tabs, sub-tabs, search, student sort column/direction, folds, and settings.
        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "sub_tab": "ooparts", "search": "ほしの" }),
        );
        assert!(!is_err, "navigate to items.ooparts succeeds: {nav}");
        assert_eq!(
            nav["page"]["active_view"], "items.ooparts",
            "active_view switched to items.ooparts"
        );
        assert_eq!(nav["search"]["query"], "ほしの", "search updated");
        aoi.read_with(vcx, |this, cx| {
            assert_eq!(this.tab, Tab::Items, "tab is Items");
            assert_eq!(this.items_sub, items::Sub::Ooparts, "items_sub is Ooparts");
            assert_eq!(this.query.read(cx).text(), "ほしの", "TextInput updated");
        });

        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "sub_tab": "blueprints" }),
        );
        assert!(!is_err, "navigate to equipment.blueprints succeeds: {nav}");
        aoi.read_with(vcx, |this, _| {
            assert_eq!(this.tab, Tab::Equipment, "tab switched to Equipment");
            assert_eq!(
                this.equipment_sub,
                equipment::Sub::Blueprints,
                "equipment_sub is Blueprints"
            );
        });

        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "tab": "students", "sort_by": "bond", "sort_dir": "asc" }),
        );
        assert!(!is_err, "navigate to students sort succeeds: {nav}");
        assert_eq!(
            nav["students_sort"]["column"], "bond",
            "sort column switched to bond"
        );
        assert_eq!(
            nav["students_sort"]["direction"], "asc",
            "sort direction switched to asc"
        );
        aoi.read_with(vcx, |this, _| {
            assert_eq!(this.sort_by, students::Column::Bond, "Aoi sort_by is Bond");
            assert_eq!(this.sort_dir, students::SortDir::Asc, "Aoi sort_dir is Asc");
        });

        // Fold open/close and unknown fold rejection.
        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "tab": "work", "fold": { "key": "work:任務", "open": true } }),
        );
        assert!(!is_err, "opening work:任務 fold succeeds: {nav}");
        aoi.read_with(vcx, |this, _| {
            assert!(this.opened.contains("work:任務"), "work:任務 fold opened");
        });

        let (is_err, nav) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "fold": { "key": "work:任務", "open": false } }),
        );
        assert!(!is_err, "closing work:任務 fold succeeds: {nav}");
        aoi.read_with(vcx, |this, _| {
            assert!(!this.opened.contains("work:任務"), "work:任務 fold closed");
        });

        let (is_err, err) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "fold": { "key": "work:存在しない", "open": true } }),
        );
        assert!(
            is_err && err["error"] == "invalid_fold",
            "unknown fold rejected: {err}"
        );

        // String fold toggles on/off, and sub_tab="all" on non-items/equipment tab is rejected.
        let (is_err, toggled_on) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "fold": "work:指名手配" }),
        );
        assert!(!is_err, "string fold toggle on succeeds: {toggled_on}");
        assert!(
            toggled_on["folds"]["opened_work"]
                .as_array()
                .expect("opened_work array")
                .iter()
                .any(|k| k == "work:指名手配"),
            "work:指名手配 opened by string fold"
        );
        let (is_err, toggled_off) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "fold": "work:指名手配" }),
        );
        assert!(!is_err, "string fold toggle off succeeds: {toggled_off}");
        assert!(
            !toggled_off["folds"]["opened_work"]
                .as_array()
                .expect("opened_work array")
                .iter()
                .any(|k| k == "work:指名手配"),
            "work:指名手配 closed by second string fold"
        );
        let (is_err, bad_all) =
            gpui_call_tool(vcx, &bridge, "navigate", &json!({ "sub_tab": "all" }));
        assert!(
            is_err && bad_all["error"] == "invalid_arguments",
            "sub_tab=all rejected on work tab: {bad_all}"
        );

        let (is_err, nav) =
            gpui_call_tool(vcx, &bridge, "navigate", &json!({ "settings_open": true }));
        assert!(!is_err, "opening settings succeeds: {nav}");
        assert_eq!(nav["page"]["active_view"], "settings", "settings active");

        // Pause and resume reflect immediately on both UI and LiveState (get_game_state).
        let (is_err, paused) =
            gpui_call_tool(vcx, &bridge, "set_paused", &json!({ "paused": true }));
        assert!(!is_err, "set_paused(true) succeeds: {paused}");
        assert_eq!(paused["paused"], true, "paused response true");
        assert_eq!(paused["status"]["kind"], "paused", "UI status is paused");
        assert!(core.is_paused(), "Core reports paused");
        assert_eq!(
            core.live_state().state_json()["paused"],
            true,
            "LiveState synced paused"
        );

        let (is_err, resumed) =
            gpui_call_tool(vcx, &bridge, "set_paused", &json!({ "paused": false }));
        assert!(!is_err, "set_paused(false) succeeds: {resumed}");
        assert_eq!(resumed["paused"], false, "resumed response false");
        assert!(!core.is_paused(), "Core reports running");

        // set_setting updates theme, follow_work, overlay, and cursor (on Windows) and persists.
        let (is_err, before_state) = gpui_call_tool(vcx, &bridge, "get_app_state", &json!({}));
        assert!(!is_err, "get_app_state succeeds: {before_state}");
        assert_eq!(
            before_state["settings"]["overlay"], true,
            "overlay defaults to true in get_app_state"
        );
        assert_eq!(
            before_state["settings"]["overlay_supported"],
            cfg!(windows),
            "overlay_supported matches Windows platform"
        );

        let setting_req = if cfg!(windows) {
            json!({ "theme": "light", "follow_work": false, "overlay": false, "cursor": "red" })
        } else {
            json!({ "theme": "light", "follow_work": false })
        };
        let (is_err, updated) = gpui_call_tool(vcx, &bridge, "set_setting", &setting_req);
        assert!(!is_err, "set_setting succeeds: {updated}");
        assert_eq!(updated["settings"]["theme"], "light", "theme is light");
        assert_eq!(
            updated["settings"]["effective_theme"], "light",
            "effective_theme is light"
        );
        assert_eq!(
            updated["settings"]["follow_work"], false,
            "follow_work is false"
        );
        vcx.read(|cx| assert!(!Theme::get(cx).dark, "GPUI Theme is light"));
        let disk = Settings::load(&core.places.settings);
        assert_eq!(disk.theme, ThemeChoice::Light, "theme persisted");
        assert!(!disk.work_follow, "follow_work persisted");
        if cfg!(windows) {
            assert_eq!(updated["settings"]["overlay"], false, "overlay is false");
            assert!(!core.overlay_enabled(), "Core overlay_enabled updated");
            assert!(!disk.overlay, "overlay persisted");
            assert_eq!(disk.cursor, CursorChoice::Red, "cursor persisted");

            let (is_err, reenabled) =
                gpui_call_tool(vcx, &bridge, "set_setting", &json!({ "overlay": true }));
            assert!(!is_err, "re-enabling overlay succeeds: {reenabled}");
            assert_eq!(reenabled["settings"]["overlay"], true, "overlay back on");
            assert!(core.overlay_enabled(), "Core overlay_enabled back on");
            assert!(
                Settings::load(&core.places.settings).overlay,
                "re-enabled overlay persisted"
            );
        } else {
            let (is_err, unsupported) =
                gpui_call_tool(vcx, &bridge, "set_setting", &json!({ "overlay": false }));
            assert!(
                is_err && unsupported["error"] == "unsupported_setting",
                "non-Windows rejects overlay toggle: {unsupported}"
            );
        }

        // Rollback when settings.json cannot be saved (replace file with a directory).
        let _ = std::fs::remove_file(&core.places.settings);
        std::fs::create_dir_all(&core.places.settings)
            .expect("create directory blocking settings save");
        let (is_err, failed) = gpui_call_tool(
            vcx,
            &bridge,
            "set_setting",
            &json!({ "theme": "dark", "follow_work": true }),
        );
        assert!(
            is_err && failed["error"] == "save_failed",
            "unwritable settings path returns save_failed: {failed}"
        );
        aoi.read_with(vcx, |this, cx| {
            assert_eq!(
                this.settings.theme,
                ThemeChoice::Light,
                "theme rolled back on save failure"
            );
            assert!(
                !this.settings.work_follow,
                "follow_work rolled back on save failure"
            );
            assert!(
                !Theme::get(cx).dark,
                "live GPUI Theme unchanged on save failure"
            );
        });
        let _ = std::fs::remove_dir(&core.places.settings);

        // Closing the window drops Aoi's bridge task so subsequent calls fail immediately.
        vcx.update(|window, _| window.remove_window());
        vcx.run_until_parked();
        let (is_err, after_close) = gpui_call_tool(vcx, &bridge, "get_app_state", &json!({}));
        assert!(is_err, "closed window returns isError: true");
        assert_eq!(
            after_close["error"], "ui_unavailable",
            "closed window returns ui_unavailable"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn gpui_ui_mcp_data_targets_reload_reserved_and_export_live_sync(cx: &mut TestAppContext) {
        let kept = populated_kept();
        let (aoi, core, bridge, dir, vcx) = open_with_ui_bridge(cx, "ops", &kept);

        // 1. get_data across all sections and filters.
        let (is_err, summary) =
            gpui_call_tool(vcx, &bridge, "get_data", &json!({ "section": "summary" }));
        assert!(!is_err, "summary succeeds: {summary}");
        assert_eq!(summary["credits"], 12_345_678, "credits in summary");
        assert_eq!(summary["counts"]["students"], 3, "3 students in summary");

        let (is_err, elephs) = gpui_call_tool(
            vcx,
            &bridge,
            "get_data",
            &json!({ "section": "items", "only_eleph": true }),
        );
        assert!(!is_err, "eleph items query succeeds: {elephs}");
        assert!(
            elephs["returned"].as_u64().expect("returned count") >= 1,
            "at least 1 eleph returned"
        );
        assert!(
            elephs["items"]
                .as_array()
                .expect("items array")
                .iter()
                .all(|i| i["eleph"] == true),
            "only_eleph returns elephs only"
        );

        let (is_err, equip) = gpui_call_tool(
            vcx,
            &bridge,
            "get_data",
            &json!({ "section": "equipment", "limit": 2 }),
        );
        assert!(!is_err, "equipment limit query succeeds: {equip}");
        assert_eq!(equip["total"], 5, "total equipment is 5");
        assert_eq!(equip["returned"], 2, "limit caps returned to 2");

        // Sort students ascending by level via navigate, then verify get_data(section="students").
        let (is_err, _) = gpui_call_tool(
            vcx,
            &bridge,
            "navigate",
            &json!({ "tab": "students", "sort_by": "level", "sort_dir": "asc" }),
        );
        assert!(!is_err, "navigate sort asc succeeds");
        let (is_err, students_asc) =
            gpui_call_tool(vcx, &bridge, "get_data", &json!({ "section": "students" }));
        assert!(!is_err, "students section succeeds: {students_asc}");
        let names_asc: Vec<&str> = students_asc["students"]
            .as_array()
            .expect("students array")
            .iter()
            .map(|s| s["name"].as_str().expect("student name"))
            .collect();
        assert_eq!(
            names_asc,
            vec!["アル", "ホシノ", "シロコ"],
            "students ordered ascending by level (70, 80, 90)"
        );

        // 2. set_target: add by name, update partially, reject unknown ID, reload_plan, then remove.
        let (is_err, unknown) = gpui_call_tool(
            vcx,
            &bridge,
            "set_target",
            &json!({ "student": 999_999, "target": { "level": 90 } }),
        );
        assert!(
            is_err && unknown["error"] == "unknown_student",
            "unknown student ID rejected: {unknown}"
        );

        let (is_err, added) = gpui_call_tool(
            vcx,
            &bridge,
            "set_target",
            &json!({
                "student": "ホシノ",
                "target": { "level": 90, "skills": [5, 7, 7, 10], "equipment": [9, 9, 9], "star": 7 },
            }),
        );
        assert!(!is_err, "set_target by name succeeds: {added}");
        assert_eq!(added["marked"], true, "student marked");
        assert_eq!(added["target"]["level"], 90, "target level 90");
        assert_eq!(added["target"]["star"], 7, "target star 7");
        let hoshino_id = added["student"]["id"].as_i64().expect("hoshino id");

        // Partial target update preserves untouched fields and allows clearing star with null.
        let (is_err, patched) = gpui_call_tool(
            vcx,
            &bridge,
            "set_target",
            &json!({ "student": hoshino_id, "target": { "level": 88, "star": null } }),
        );
        assert!(!is_err, "partial set_target succeeds: {patched}");
        assert_eq!(patched["target"]["level"], 88, "level updated to 88");
        assert_eq!(
            patched["target"]["skills"],
            json!([5, 7, 7, 10]),
            "existing skills preserved"
        );
        assert!(patched["target"]["star"].is_null(), "star cleared to null");

        let (is_err, plan_data) =
            gpui_call_tool(vcx, &bridge, "get_data", &json!({ "section": "plan" }));
        assert!(!is_err, "plan data succeeds: {plan_data}");
        assert_eq!(
            plan_data["targets"].as_array().expect("targets").len(),
            1,
            "1 target in plan"
        );
        assert!(
            !plan_data["needs"].as_array().expect("needs").is_empty(),
            "plan calculates needs for marked student"
        );
        let (is_err, shops_data) = gpui_call_tool(
            vcx,
            &bridge,
            "get_data",
            &json!({ "section": "shops", "shop": "総力戦" }),
        );
        assert!(!is_err, "shops section succeeds: {shops_data}");
        assert_eq!(shops_data["returned"], 1, "1 shop matched 総力戦");
        for part in [
            "farm",
            "schools",
            "commissions",
            "bounties",
            "schedule",
            "month_end",
        ] {
            let (is_err, sub) = gpui_call_tool(
                vcx,
                &bridge,
                "get_data",
                &json!({ "section": "work", "part": part }),
            );
            assert!(!is_err, "work part {part} succeeds: {sub}");
            assert_eq!(sub["part"], part, "work part echoed for {part}");
        }

        let version_before = core.snapshot().plan_version;
        let (is_err, reloaded) = gpui_call_tool(vcx, &bridge, "reload_plan", &json!({}));
        assert!(!is_err, "reload_plan succeeds: {reloaded}");
        assert_eq!(
            reloaded["plan_version"],
            version_before + 1,
            "reload_plan increments plan_version"
        );

        // 3. set_reserved for both 任務 Hard and 月末ショップ + invalid key rejection.
        let hard_id = core.snapshot().hard.first().expect("hard card exists").id;
        let (is_err, hard_res) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({ "shop": "任務 Hard", "id": hard_id, "reserved": true }),
        );
        assert!(!is_err, "reserve hard card succeeds: {hard_res}");
        assert!(
            core.snapshot().reserved.contains(&Reserve {
                shop: work::HARD.to_owned(),
                id: hard_id,
                coin: work::AP.to_owned(),
            }),
            "hard card reserved in Core snapshot"
        );

        let (raid_card_id, raid_coin) = {
            let snap = core.snapshot();
            let raid = snap
                .month_end
                .iter()
                .find(|s| s.name == "総力戦")
                .expect("総力戦 in month_end");
            let card = raid.cards.first().expect("card in 総力戦");
            (card.id, raid.coins[card.coin].name.clone())
        };
        let (is_err, shop_res) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({
                "shop": "総力戦",
                "id": raid_card_id,
                "coin": raid_coin,
                "reserved": true,
            }),
        );
        assert!(!is_err, "reserve month-end card succeeds: {shop_res}");
        assert_eq!(shop_res["reserved_count"], 2, "2 total reservations");

        // Query work data filtered to reserved only.
        let (is_err, work_hard) = gpui_call_tool(
            vcx,
            &bridge,
            "get_data",
            &json!({ "section": "work", "part": "hard", "only_reserved": true }),
        );
        assert!(!is_err, "work hard query succeeds: {work_hard}");
        assert_eq!(
            work_hard["returned"], 1,
            "only_reserved returns the 1 reserved hard card"
        );
        assert!(
            work_hard["hard_daily_ap"].as_u64().expect("hard AP") > 0,
            "hard_daily_ap > 0 when reserved"
        );

        let (is_err, work_all) =
            gpui_call_tool(vcx, &bridge, "get_data", &json!({ "section": "work" }));
        assert!(!is_err, "full work section succeeds: {work_all}");
        assert!(
            work_all["bounties"].is_array()
                && work_all["schools"].is_array()
                && work_all["commissions"].is_object()
                && work_all["month_end"].is_array(),
            "work section carries bounties/schools/commissions/month_end"
        );

        // Invalid reservation keys are rejected.
        let (is_err, bad_shop) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({ "shop": "不明なショップ", "id": 1, "reserved": true }),
        );
        assert!(
            is_err && bad_shop["error"] == "invalid_reserve_key",
            "unknown shop rejected: {bad_shop}"
        );
        let (is_err, bad_card) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({ "shop": "任務 Hard", "id": 999_999, "reserved": true }),
        );
        assert!(
            is_err && bad_card["error"] == "invalid_reserve_key",
            "unknown hard card rejected: {bad_card}"
        );
        let (is_err, unread_shop) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({ "shop": "大決戦", "id": 10005, "reserved": true }),
        );
        assert!(
            is_err && unread_shop["error"] == "shop_not_read",
            "unread month-end shop rejected: {unread_shop}"
        );

        // Unreserve and remove target.
        let (is_err, unres) = gpui_call_tool(
            vcx,
            &bridge,
            "set_reserved",
            &json!({ "shop": "任務 Hard", "id": hard_id, "reserved": false }),
        );
        assert!(
            !is_err && unres["reserved"] == false,
            "unreserve succeeds: {unres}"
        );
        let (is_err, removed) = gpui_call_tool(
            vcx,
            &bridge,
            "set_target",
            &json!({ "student": hoshino_id, "target": null }),
        );
        assert!(
            !is_err && removed["marked"] == false,
            "removing target succeeds: {removed}"
        );
        aoi.read_with(vcx, |this, _| {
            assert!(
                this.shown.targets.is_empty(),
                "Aoi UI snapshot reflects removed target"
            );
        });

        // 4. export and list_saved.
        let (is_err, exp) = gpui_call_tool(vcx, &bridge, "export", &json!({}));
        assert!(!is_err, "export succeeds: {exp}");
        let exported_path = PathBuf::from(exp["path"].as_str().expect("export path string"));
        assert!(exported_path.is_file(), "exported file exists on disk");

        let (is_err, saved) = gpui_call_tool(vcx, &bridge, "list_saved", &json!({}));
        assert!(!is_err, "list_saved succeeds: {saved}");
        assert_eq!(saved["count"], 1, "list_saved reports 1 exported file");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
