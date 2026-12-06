//! Capturing the game's window, on Windows, where Blue Archive runs.

use std::{
    sync::{
        Arc, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use image::RgbImage;
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

use super::{Board, Game, Latest, Sight, gpu::CapturePipeline};
use crate::live::{CaptureBackend, CaptureSource, FrameMeta, LiveState};

const GAME: &str = "BlueArchive.exe";
/// How often the game's window is looked for, and the frame rate measured.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
/// WGC minimum update interval: 28 ms skips odd 60 Hz `VSync` frames (16.67 ms) cleanly while
/// leaving > 5 ms OS jitter headroom below every second 60 Hz `VSync` (33.33 ms).
const WGC_MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(28);
/// Early-arrival OS `VSync` jitter tolerance for phase-locked `CallbackPacer` deadlines.
const JITTER_TOLERANCE: Duration = Duration::from_millis(4);

type CaptureError = Box<dyn std::error::Error + Send + Sync>;

/// Physical-pixel geometry of the game window's client area, used for both WGC cropping
/// and aligning Aoi's transparent overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientArea {
    /// Offset and size `(left, top, width, height)` inside the WGC capture texture.
    pub crop: (u32, u32, u32, u32),
    /// Desktop coordinates `(x, y)` of the client area's top-left corner in physical pixels.
    pub origin: (i32, i32),
    /// Client area dimensions `(width, height)` in physical pixels.
    pub size: (u32, u32),
    /// Whether this window is currently the foreground window.
    pub in_front: bool,
}

/// Whether `window` is currently the foreground window.
fn in_front(window: isize) -> bool {
    // SAFETY: `GetForegroundWindow` takes no arguments and its returned handle is only compared.
    let front = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    front as isize == window
}

/// Where a window's client area lies in the capture's frames and on the desktop, in physical
/// pixels whatever DPI awareness the process runs with. A frame holds the window's visible frame
/// (DWM's extended frame bounds): the title bar above the client area and a border around it.
pub(crate) fn client_area(window: isize) -> Option<ClientArea> {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::ClientToScreen,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            WindowsAndMessaging::{GetClientRect, IsIconic},
        },
    };
    // SAFETY: `IsIconic` only inspects window style bits for the given HWND.
    if unsafe { IsIconic(window as _) } != 0 {
        return None;
    }
    let empty = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let (mut client, mut frame, mut origin) = (empty, empty, POINT { x: 0, y: 0 });
    // SAFETY: the rects and the point outlive the calls; the thread's
    // awareness is restored.
    let ok = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let ok = GetClientRect(window as _, &raw mut client) != 0
            && ClientToScreen(window as _, &raw mut origin) != 0
            && DwmGetWindowAttribute(
                window as _,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&raw mut frame).cast(),
                size_of::<RECT>() as u32,
            ) == 0;
        SetThreadDpiAwarenessContext(previous);
        ok
    };
    let offset = |a: i32, b: i32| u32::try_from(a - b).ok();
    if !ok {
        return None;
    }
    let width = offset(client.right, client.left)?;
    let height = offset(client.bottom, client.top)?;
    Some(ClientArea {
        crop: (
            offset(origin.x, frame.left)?,
            offset(origin.y, frame.top)?,
            width,
            height,
        ),
        origin: (origin.x, origin.y),
        size: (width, height),
        in_front: in_front(window),
    })
}

/// Phase-locked, lock-free per-callback frame pacer driven by `Latest`'s shared atomic target
/// interval and wake generation counter so early WGC frames are dropped before Win32 geometry
/// queries or GPU texture copies without beat-dropping jittery 60 Hz `VSync` arrivals.
#[derive(Debug, Default)]
struct CallbackPacer {
    /// Phase-locked target deadline for the next accepted frame under `last_interval`.
    next_due: Option<Instant>,
    /// Timestamp of the last accepted frame (used to re-anchor when `target_interval_ms` changes).
    last_committed: Option<Instant>,
    /// Interval that produced `next_due`.
    last_interval: Option<Duration>,
    seen_wake_gen: u64,
}

impl CallbackPacer {
    fn is_due(&mut self, now: Instant, target_interval_us: u32, wake_gen: u64) -> bool {
        if wake_gen != self.seen_wake_gen {
            self.seen_wake_gen = wake_gen;
            self.reset();
        }
        let interval = Duration::from_micros(u64::from(target_interval_us));
        let tolerance = JITTER_TOLERANCE.min(interval / 4);
        let deadline = if self.last_interval == Some(interval) {
            self.next_due
        } else {
            self.last_committed.map(|last| last + interval)
        };
        deadline.is_none_or(|due| due.saturating_duration_since(now) <= tolerance)
    }

    fn commit(&mut self, now: Instant, target_interval_us: u32) {
        let interval = Duration::from_micros(u64::from(target_interval_us));
        let tolerance = JITTER_TOLERANCE.min(interval / 4);
        let next_due = match (self.next_due, self.last_interval) {
            // Within +/- tolerance OS jitter: advance strictly from `prev_due` so early jitter
            // never exceeds `1 / interval` and late jitter never ratchets phase forward.
            (Some(prev_due), Some(prev_interval))
                if prev_interval == interval && now <= prev_due + tolerance =>
            {
                prev_due + interval
            }
            // First frame, mode switch, or late arrival after a stall: re-anchor from `now`
            // so a gap never triggers back-to-back burst accepts.
            _ => now + interval,
        };
        self.next_due = Some(next_due);
        self.last_committed = Some(now);
        self.last_interval = Some(interval);
    }

    fn reset(&mut self) {
        self.next_due = None;
        self.last_committed = None;
        self.last_interval = None;
    }
}

struct Capture {
    latest: Arc<Latest>,
    live: LiveState,
    /// The game's window handle.
    window: isize,
    /// Last observed foreground state of `window` to notify pacing only on transitions.
    last_in_front: Option<bool>,
    /// Lock-free WGC callback pacer synced with `Latest::target_interval_ms` and `pace_wake_gen`.
    pacer: CallbackPacer,
}

impl GraphicsCaptureApiHandler for Capture {
    type Flags = (Arc<Latest>, LiveState, isize);
    type Error = CaptureError;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (latest, live, window) = ctx.flags;
        Ok(Self {
            latest,
            live,
            window,
            last_in_front: None,
            pacer: CallbackPacer::default(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        // Skip Win32 geometry queries and GPU copies entirely while paused or while a phone/cast
        // stream owns recognition.
        if self.latest.window_intake_blocked() {
            self.last_in_front = None;
            self.pacer.reset();
            return Ok(());
        }
        let front = in_front(self.window);
        if self.last_in_front != Some(front) {
            self.last_in_front = Some(front);
            self.latest.note_window_front(front);
        }
        let now = Instant::now();
        let target_us = self.latest.target_interval_us();
        if !self
            .pacer
            .is_due(now, target_us, self.latest.pace_wake_gen())
        {
            return Ok(());
        }
        let (width, height) = (frame.width(), frame.height());
        let area = client_area(self.window)
            .filter(|a| a.crop.0 + a.crop.2 <= width && a.crop.1 + a.crop.3 <= height);
        let client = area.map_or((0, 0, width, height), |a| a.crop);
        let origin = area.map(|a| a.origin);
        let front = area.map_or(front, |a| a.in_front);

        // Asynchronous GPU-resident path: copy only the client area into the incoming GPU
        // texture slot without dispatching compute shaders or calling `Map(READ)`.
        // SAFETY: `frame` is live for the duration of `on_frame_arrived` and holds a valid
        // D3D11 texture on the capture session's device.
        let raw_tex = unsafe { frame.as_raw_texture() };
        let gpu_result = {
            let mut guard = self
                .latest
                .gpu
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // SAFETY: `raw_tex` is a valid D3D11 texture for the duration of `on_frame_arrived`.
            let tex_device = unsafe { raw_tex.GetDevice().ok() };
            let same_device = guard
                .as_ref()
                .is_some_and(|pipe| tex_device.as_ref().is_none_or(|dev| pipe.same_device(dev)));
            if !same_device {
                *guard = CapturePipeline::from_texture(raw_tex).ok();
            }
            let res = guard
                .as_mut()
                .map(|pipe| pipe.copy_incoming(raw_tex, client));
            if matches!(res, Some(Err(_))) {
                *guard = None;
            }
            res
        };
        if let Some(Ok(dims)) = gpu_result {
            if let Some(size) = dims {
                self.pacer.commit(now, target_us);
                self.live.record_frame(FrameMeta {
                    source: CaptureSource::Window,
                    origin,
                    size,
                    in_front: front,
                    backend: CaptureBackend::Gpu,
                    frame_changed: false,
                    now: Instant::now(),
                });
                self.latest.notify_gpu_incoming();
            }
            return Ok(());
        }

        // Fallback CPU path if D3D11 compute shaders are unavailable on the adapter.
        let mut buffer = frame.buffer()?;
        let (left, top, w, h) = client;
        let pixels = buffer.as_nopadding_buffer()?;
        let rgb = super::client_rgb(pixels, width, (left, top, w, h));
        if let Some(image) = RgbImage::from_raw(w, h, rgb) {
            self.pacer.commit(now, target_us);
            self.live.record_frame(FrameMeta {
                source: CaptureSource::Window,
                origin,
                size: (w, h),
                in_front: front,
                backend: CaptureBackend::Cpu,
                frame_changed: true,
                now: Instant::now(),
            });
            self.latest.put_window(image);
        }
        Ok(())
    }
}

/// Whether a process's exe path is the game's.
fn is_game(path: &str) -> bool {
    path.rsplit('\\')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(GAME))
}

/// The path of a process's exe. The game runs as administrator, which denies
/// `Window::process_name`; the limited query is allowed.
fn process_path(pid: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    // SAFETY: the handle is checked and closed; the buffer outlives the call and
    // `len` holds its size.
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &raw mut len,
        );
        CloseHandle(process);
        ok
    };
    (ok != 0).then(|| String::from_utf16_lossy(&buffer[..len as usize]))
}

fn game_window() -> Option<Window> {
    Window::enumerate().ok()?.into_iter().find(|window| {
        window
            .process_id()
            .ok()
            .and_then(process_path)
            .is_some_and(|path| is_game(&path))
            && window.title().is_ok_and(|title| !title.is_empty())
    })
}

fn capture(
    window: Window,
    latest: Arc<Latest>,
    live: LiveState,
) -> Result<CaptureControl<Capture, CaptureError>, String> {
    let settings = Settings::new(
        window,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(WGC_MIN_UPDATE_INTERVAL),
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        (latest, live, window.as_raw_hwnd() as isize),
    );
    Capture::start_free_threaded(settings).map_err(|err| err.to_string())
}

/// Keeps Windows from running the app at efficiency speeds (`EcoQoS`) while its window is not in
/// front: the frames then take longer to read, and more of the CPU's time. On 2026-11-07 the
/// GPUI window (v0.4.0) was slowed so, reading the same frames at 178% of a core against 147%.
fn run_at_full_speed() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    // Controlled (the mask), and off (the state).
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    #[allow(clippy::cast_possible_truncation)] // A dozen bytes.
    let size = size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    // SAFETY: the state outlives the call, which reads `size` bytes of it.
    let ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size,
        )
    };
    if ok == 0 {
        eprintln!(
            "Windows may slow the reading down: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// Looks for the game's window every `LOOK_INTERVAL`, captures it into
/// `latest`, updates `live` geometry/lifecycle, and tells the frame rate of the `frames` read.
pub(super) fn look(board: &Board, latest: &Arc<Latest>, live: &LiveState, frames: &AtomicU32) {
    run_at_full_speed();
    let mut session: Option<(Window, CaptureControl<Capture, CaptureError>)> = None;
    let mut since = Instant::now();
    board.update(|_| {});
    loop {
        thread::sleep(LOOK_INTERVAL);
        if session
            .as_ref()
            .is_some_and(|(window, control)| !window.is_valid() || control.is_finished())
        {
            if let Some((_, control)) = session.take() {
                let _ = control.stop();
            }
            latest.clear_gpu();
            live.note_source_gone(CaptureSource::Window);
            // The phone's screen and the pause outlast the game's window.
            board.update(|seen| {
                seen.game = Game::Absent;
                seen.sight = Sight::Other;
            });
        }
        if session.is_none()
            && let Some(window) = game_window()
        {
            let hwnd = window.as_raw_hwnd() as isize;
            match capture(window, latest.clone(), live.clone()) {
                Ok(control) => {
                    session = Some((window, control));
                    latest.dropped.store(0, Ordering::Relaxed);
                    let area = client_area(hwnd);
                    live.set_game_window_hwnd(Some(hwnd));
                    live.note_source_found(
                        CaptureSource::Window,
                        area.map(|a| a.origin),
                        area.map(|a| a.size),
                        area.map_or_else(|| in_front(hwnd), |a| a.in_front),
                    );
                    board.update(|seen| seen.game = Game::Captured);
                }
                Err(message) => {
                    live.note_capture_error(Some(message.clone()));
                    board.update(|seen| seen.game = Game::Failed(message));
                }
            }
        } else if let Some((window, _)) = session.as_ref()
            && latest.is_paused()
        {
            let hwnd = window.as_raw_hwnd() as isize;
            let area = client_area(hwnd);
            live.note_window_geometry(
                area.map(|a| a.origin),
                area.map(|a| a.size),
                area.map_or_else(|| in_front(hwnd), |a| a.in_front),
            );
        }
        let fps = frames.swap(0, Ordering::Relaxed) as f32 / since.elapsed().as_secs_f32();
        since = Instant::now();
        board.update(|seen| {
            seen.fps = (fps * 10.0).round() / 10.0;
            seen.dropped = latest.dropped.load(Ordering::Relaxed);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{CallbackPacer, JITTER_TOLERANCE, WGC_MIN_UPDATE_INTERVAL, is_game};

    #[test]
    fn the_game_is_known_by_its_exe_name() {
        assert!(is_game(r"D:\Games\BlueArchive\BlueArchive.exe"));
        assert!(is_game(r"C:\Nexon\bluearchive.EXE"));
        assert!(!is_game(r"C:\Tools\BlueArchive.exe.bak"));
        assert!(!is_game(r"C:\Tools\NotBlueArchive.exe"));
    }

    #[test]
    fn callback_pacer_applies_dynamic_intervals_and_immediate_wake_generation() {
        let t0 = Instant::now();
        let mut pacer = CallbackPacer::default();
        let active_us = super::super::READING.as_micros() as u32;
        let resting_us = super::super::RESTING.as_micros() as u32;

        assert!(pacer.is_due(t0, active_us, 0), "initial frame is due");
        assert!(
            pacer.is_due(t0 + Duration::from_millis(5), active_us, 0),
            "uncommitted check stays due"
        );
        pacer.commit(t0, active_us);
        assert!(
            !pacer.is_due(t0 + Duration::from_millis(29), active_us, 0),
            "29 ms frame (> 4 ms early) dropped under 33.35 ms active interval"
        );
        assert!(
            pacer.is_due(t0 + Duration::from_millis(31), active_us, 0),
            "31 ms jittered frame (<= 4 ms early) accepted under 33.35 ms active interval"
        );
        pacer.commit(t0 + Duration::from_millis(31), active_us);

        // Dynamic interval widens to 300 ms resting: early frames dropped before Win32/GPU work.
        assert!(
            !pacer.is_due(t0 + Duration::from_millis(200), resting_us, 0),
            "169 ms later is dropped under 300 ms resting interval"
        );
        assert!(
            pacer.is_due(t0 + Duration::from_millis(331), resting_us, 0),
            "300 ms later is accepted under resting interval"
        );
        pacer.commit(t0 + Duration::from_millis(331), resting_us);

        // Wake generation bump wakes immediately even 1 ms after a resting frame.
        assert!(
            pacer.is_due(t0 + Duration::from_millis(332), active_us, 1),
            "bumped wake_gen accepts frame immediately without waiting out resting window"
        );
        pacer.commit(t0 + Duration::from_millis(332), active_us);

        // Reset clears deadline state (used on pause/unblock).
        pacer.reset();
        assert!(
            pacer.is_due(t0 + Duration::from_millis(333), active_us, 1),
            "reset makes next frame due immediately"
        );
    }

    #[test]
    fn callback_pacer_holds_near_30fps_on_jittery_30hz_and_caps_1000hz_under_30fps() {
        assert!(
            WGC_MIN_UPDATE_INTERVAL > Duration::from_millis(20)
                && WGC_MIN_UPDATE_INTERVAL <= Duration::from_millis(28),
            "WGC_MIN_UPDATE_INTERVAL skips odd 60 Hz VSyncs while leaving > 5 ms jitter headroom"
        );
        assert!(
            JITTER_TOLERANCE <= Duration::from_millis(4),
            "early-jitter tolerance stays within 4 ms"
        );

        let active_us = super::super::READING.as_micros() as u32;
        let t0 = Instant::now();

        // 1. 3 seconds of jittery 30 Hz arrivals (every 2nd 60 Hz VSync = 33.33 ms +/- 2 ms).
        let jitter_pattern: [i64; 6] = [-2, 2, -1, 1, -2, 2];
        let mut jitter_pacer = CallbackPacer::default();
        let mut jitter_frames = Vec::new();
        for i in 0u64..90 {
            let nominal_ms = (i as f64 * (1000.0 / 30.0)).round() as i64;
            let jitter = if i == 0 {
                0
            } else {
                jitter_pattern[(i as usize) % jitter_pattern.len()]
            };
            let ts = t0 + Duration::from_millis((nominal_ms + jitter).max(0) as u64);
            if jitter_pacer.is_due(ts, active_us, 0) {
                jitter_pacer.commit(ts, active_us);
                jitter_frames.push(ts);
            }
        }
        let jitter_fps = (jitter_frames.len() - 1) as f64 / 3.0;
        assert!(
            (27.0..=30.0).contains(&jitter_fps),
            "jittery 30 Hz arrivals must hold ~28-29 fps without beat-dropping to 15-20 fps (got {jitter_fps:.2} fps)"
        );

        // 2. 3 seconds of 1000 Hz arrivals (1 ms apart) must cap strictly <= 30 fps long-run.
        let mut fast_pacer = CallbackPacer::default();
        let mut fast_frames = Vec::new();
        for ms in 0u64..=3000 {
            let ts = t0 + Duration::from_millis(ms);
            if fast_pacer.is_due(ts, active_us, 0) {
                fast_pacer.commit(ts, active_us);
                fast_frames.push(ms);
            }
        }
        let fast_fps = (fast_frames.len() - 1) as f64 / 3.0;
        assert!(
            (28.5..=30.0).contains(&fast_fps),
            "1000 Hz stream must cap strictly <= 30 fps long-run (got {fast_fps:.2} fps)"
        );

        // 3. A 50 ms stall mid-stream on 1000 Hz must re-anchor cleanly with no double-accept burst.
        let mut pacer_stall = CallbackPacer::default();
        let mut accepted_stall = Vec::new();
        for ms in (0u64..=100).chain(150u64..=300) {
            let ts = t0 + Duration::from_millis(ms);
            if pacer_stall.is_due(ts, active_us, 0) {
                pacer_stall.commit(ts, active_us);
                accepted_stall.push(ms);
            }
        }
        let min_gap = accepted_stall
            .windows(2)
            .map(|w| w[1] - w[0])
            .min()
            .unwrap_or(0);
        assert!(
            min_gap >= 29,
            "stall recovery must never double-accept frames back-to-back (min_gap={min_gap} ms)"
        );
    }
}
