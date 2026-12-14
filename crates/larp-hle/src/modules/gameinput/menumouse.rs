//! The mouse on the title's menus and map, ported from Darner's
//! `gameinput.rs` (v2026.12.04.01): the system cursor shows and points.
//!
//! On a menu the item under the cursor is selected (`mouselook`'s screen
//! hook), left click is A, right click B, the wheel the d-pad's up and
//! down, the side buttons the shoulders. On the map the cursor is the map's
//! own: dragging with the left (or middle) button pans it 1:1, the wheel
//! zooms about the cursor, a left click (no drag) is A (a waypoint;
//! `LARP_MAP_CLICK=double`: a double click), right click B, a middle click X.
//!
//! The window's thread feeds it (`window_message`), the poll takes the pad
//! it makes (`pad`), the title's map and menu threads take the cursor, drag
//! and zoom (`mouselook`).
//!
//! A PlayStation pad's touchpad moves the map too (`touch_map`, as
//! LarpCity's #2490): one finger pans it, two zoom it about the middle, as
//! fast as `LARP_DS_TOUCHPAD_MAP_SPEED` says.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{A, B, DOWN, LEFT_SHOULDER, PadState, RIGHT_SHOULDER, UP, X};

/// What the mouse is for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiMode {
    /// The world (or F10, or no hooks): not the menus'.
    #[default]
    None,
    Menu,
    Map,
}

/// Drag past this (squared pixels) before the map pans.
const DRAG_THRESHOLD_SQ: i32 = 16;
// WM_MOUSEMOVE carries the button state at the time of the move.
const MK_LBUTTON: usize = 0x0001;
const MK_MBUTTON: usize = 0x0010;
/// Client-pixel motion squared required on the open map before mouse takes over the map cursor
/// (ignores stationary/synthetic `WM_MOUSEMOVE` messages when a gamepad user opens the map).
const MAP_CURSOR_ACTIVATE_SQ: i32 = 4;
/// A click's button is pressed at least this long and for this many polls
/// of the pad (a frame of 40 ms or more would see a fixed 80 ms press once
/// or not at all), and no longer than the most.
const PULSE_MIN: Duration = Duration::from_millis(60);
const PULSE_MIN_POLLS: u32 = 2;
const PULSE_MAX: Duration = Duration::from_millis(150);
/// The second click of a double click on the map lands this close (squared
/// client pixels) to the first.
const DOUBLE_CLICK_SQ: i32 = 100;

/// What places a waypoint on the map (`LARP_MAP_CLICK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MapClick {
    /// The default: one click, as before.
    Single,
    /// `double`: a double click, so a click to grab the map marks nothing.
    Double,
}

fn map_click() -> MapClick {
    static MODE: std::sync::OnceLock<MapClick> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("LARP_MAP_CLICK").ok().as_deref().map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("double") || v == "2" => MapClick::Double,
            _ => MapClick::Single,
        };
        tracing::info!(?mode, "map: a waypoint takes a {} left click (LARP_MAP_CLICK=single|double)",
            if mode == MapClick::Double { "double" } else { "single" });
        mode
    })
}

/// The longest gap between the two clicks of a double click: the system's.
fn double_click_gap() -> Duration {
    // SAFETY: a plain query.
    let ms = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
    Duration::from_millis(u64::from(ms.clamp(200, 900)))
}

#[derive(Clone, Copy, Debug)]
struct Pulse {
    button: u32,
    at: Instant,
    polls: u32,
}
/// A wheel notch on a menu: pressed this long, then let go this long.
const WHEEL_PULSE: Duration = Duration::from_millis(70);
const WHEEL_GAP: Duration = Duration::from_millis(40);

/// One drag step since the map last took one: where the cursor was and is
/// (normalized to the client area), and by how many pixels it moved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DragStep {
    pub prev_norm: [f32; 2],
    pub cur_norm: [f32; 2],
    pub dx_px: i32,
    pub dy_px: i32,
}

static CURSOR_X: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_Y: AtomicU32 = AtomicU32::new(0x3f00_0000);
static HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static HOVER_TAKEN: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static ZOOM_WHEEL: AtomicI32 = AtomicI32::new(0);
static DRAG: Mutex<Option<DragStep>> = Mutex::new(None);

/// The touchpad's pan (in shares of the screen) and zoom (in the wheel's
/// units) since the map last took them. Apart from the mouse's, which any
/// input of the pad drops (`on_pad_activity`): a finger on the touchpad is
/// the pad's own.
///
/// A pad whose reports come slower than the map's frames (a weak Bluetooth
/// link: 30 ms apart) would move the map in some frames and not in others:
/// what a report brings is then handed out evenly until the next one is due.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct TouchMap {
    /// Pan across and down, and zoom, for the map's next frame.
    ready: [f32; 3],
    /// The same, still to come until `due`.
    queued: [f32; 3],
    /// When `queued` was last shared out.
    shared: Option<Instant>,
    due: Option<Instant>,
    /// When the pad last reported, and how far apart its reports are: zero
    /// while they are fast enough to need no sharing out.
    reported: Option<Instant>,
    gap: Duration,
    /// Reports in a row that came right after the one before.
    close: u32,
}

/// Reports closer than this come with nearly every frame of the map.
const TOUCH_FAST: Duration = Duration::from_millis(12);
/// This many of them in a row make a fast link; a weak one holds a report
/// back now and then and brings two at once.
const TOUCH_CLOSE: u32 = 4;
/// Further apart than this, the pad was away: that says nothing of the
/// link's pace.
const TOUCH_AWAY: Duration = Duration::from_millis(100);

static TOUCH_MAP: Mutex<TouchMap> = Mutex::new(TouchMap {
    ready: [0.0; 3],
    queued: [0.0; 3],
    shared: None,
    due: None,
    reported: None,
    gap: Duration::ZERO,
    close: 0,
});
/// `LARP_DS_TOUCHPAD_MAP_SPEED`: 1 (the default) is the finger's own pace
/// over the screen.
static TOUCH_SPEED: LazyLock<f32> =
    LazyLock::new(|| touch_speed(std::env::var("LARP_DS_TOUCHPAD_MAP_SPEED").ok().as_deref()));
const TOUCH_SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.25..=3.0;

fn touch_speed(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|speed| speed.is_finite())
        .map_or(1.0, |speed| speed.clamp(*TOUCH_SPEED_RANGE.start(), *TOUCH_SPEED_RANGE.end()))
}
/// A virtual screen in pixels, for a pan without the map's ray cast.
const TOUCH_PX: [f32; 2] = [1280.0, 720.0];
/// The longest step of the pan: split about the middle, both its ends stay
/// where the ray cast meets the map (`mouselook::drag_world_delta`).
const TOUCH_REACH: [f32; 2] = [0.8, 0.7];

impl TouchMap {
    /// A report of the pad, whether it moves the map or not.
    fn report(&mut self, pan: [f32; 2], zoom: i32, speed: f32, now: Instant) {
        self.share_out(now);
        if let Some(last) = self.reported.replace(now) {
            let gap = now.saturating_duration_since(last);
            if gap <= TOUCH_FAST {
                self.close = self.close.saturating_add(1);
                if self.close >= TOUCH_CLOSE {
                    self.gap = Duration::ZERO;
                }
            } else {
                self.close = 0;
                if gap <= TOUCH_AWAY {
                    self.gap = gap;
                }
            }
        }
        self.due = Some(now + self.gap);
        if pan.iter().all(|d| d.is_finite()) {
            self.queued[0] += pan[0] * speed;
            self.queued[1] += pan[1] * speed;
        }
        self.queued[2] += zoom as f32 * speed;
    }

    /// Makes ready the part of `queued` whose time has come.
    fn share_out(&mut self, now: Instant) {
        // A report reads the clock before it has the lock: the map may have
        // taken its frame since.
        let since = self.shared.unwrap_or(now);
        let now = now.max(since);
        self.shared = Some(now);
        let part = match self.due {
            // (not zero: `since` is no later than `now`)
            Some(due) if now < due => (now - since).as_secs_f32() / (due - since).as_secs_f32(),
            _ => 1.0,
        };
        for (ready, queued) in self.ready.iter_mut().zip(&mut self.queued) {
            let share = *queued * part;
            *ready += share;
            *queued -= share;
        }
    }

    /// Drops the motion, not the link's pace.
    fn clear(&mut self) {
        self.ready = [0.0; 3];
        self.queued = [0.0; 3];
    }

    /// Takes the pan that is ready, as a drag about the middle of the
    /// screen, and the zoom in whole units (the rest stays).
    fn take(&mut self, now: Instant) -> (Option<DragStep>, i32) {
        self.share_out(now);
        let pan = [self.ready[0], self.ready[1]];
        let zoom = self.ready[2].trunc();
        self.ready = [0.0, 0.0, self.ready[2] - zoom];
        let drag = (pan != [0.0; 2]).then(|| {
            let d: [f32; 2] = std::array::from_fn(|i| pan[i].clamp(-TOUCH_REACH[i], TOUCH_REACH[i]));
            DragStep {
                prev_norm: [0.5 - 0.5 * d[0], 0.5 - 0.5 * d[1]],
                cur_norm: [0.5 + 0.5 * d[0], 0.5 + 0.5 * d[1]],
                dx_px: (d[0] * TOUCH_PX[0]).round() as i32,
                dy_px: (d[1] * TOUCH_PX[1]).round() as i32,
            }
        });
        (drag, zoom as i32)
    }
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor, normalized to the client area (0..1 each way).
pub fn cursor_norm() -> [f32; 2] {
    [f32::from_bits(CURSOR_X.load(Ordering::Relaxed)), f32::from_bits(CURSOR_Y.load(Ordering::Relaxed))]
}

/// The cursor, if it moved since a menu last took it.
pub fn take_hover_if_moved() -> Option<[f32; 2]> {
    let seq = HOVER_SEQ.load(Ordering::Acquire);
    (HOVER_TAKEN.swap(seq, Ordering::AcqRel) != seq).then(cursor_norm)
}

/// The map's cursor follows the mouse (it moved, clicked or scrolled on the map).
pub fn map_cursor_active() -> bool {
    MAP_CURSOR_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_map_cursor_active(on: bool) {
    MAP_CURSOR_ACTIVE.store(on, Ordering::Relaxed);
}

/// The wheel's delta on the map since it was last taken (positive: in).
pub fn take_zoom_wheel() -> i32 {
    ZOOM_WHEEL.swap(0, Ordering::AcqRel)
}

/// The drag since it was last taken.
pub fn take_drag() -> Option<DragStep> {
    lock(&DRAG).take()
}

/// The touchpad's gestures on the open map (`touchpad::TouchOutput`), from
/// the pad's reader thread with each report.
pub(super) fn touch_map(pan: [f32; 2], zoom: i32, now: Instant) {
    if pan != [0.0; 2] || zoom != 0 {
        // The pad's reticle has the map, not a mouse left in a corner: the
        // zoom goes about the middle (`mouselook::map_cam_returned`).
        set_map_cursor_active(false);
    }
    lock(&TOUCH_MAP).report(pan, zoom, *TOUCH_SPEED, now);
}

/// The touchpad's pan and zoom for this frame of the map.
pub fn take_touch_map() -> (Option<DragStep>, i32) {
    lock(&TOUCH_MAP).take(Instant::now())
}

/// Drops what the touchpad queued for the map.
pub fn clear_touch_map() {
    lock(&TOUCH_MAP).clear();
}

/// Drops what the mouse and the touchpad queued for the map.
pub fn clear_map_inputs() {
    ZOOM_WHEEL.store(0, Ordering::Relaxed);
    *lock(&DRAG) = None;
    clear_touch_map();
}

/// Discard any gesture interrupted by focus loss or the F10 overlay.
pub(super) fn cancel() {
    lock(&UI).sync(UiMode::None);
}

/// Real host gamepad input arrived: yield the map cursor back to the controller
/// immediately so a resting Windows cursor never blocks gamepad map navigation.
pub(crate) fn on_pad_activity() {
    let was_cursor = MAP_CURSOR_ACTIVE.swap(false, Ordering::Relaxed);
    let had_wheel = ZOOM_WHEEL.swap(0, Ordering::Relaxed) != 0;
    if !was_cursor && !had_wheel {
        return;
    }
    let mut ui = lock(&UI);
    let mode = ui.mode;
    *ui = Ui { mode, ..Default::default() };
    *lock(&DRAG) = None;
}

#[derive(Clone, Copy, Debug, Default)]
struct Held {
    down: bool,
    origin: (i32, i32),
    last: (i32, i32),
    origin_norm: [f32; 2],
    last_norm: [f32; 2],
    dragged: bool,
}

impl Held {
    fn release(&mut self) -> bool {
        let was = std::mem::take(self);
        was.down && !was.dragged
    }

    fn press(&mut self, at: (i32, i32), norm: [f32; 2]) {
        *self = Held { down: true, origin: at, last: at, origin_norm: norm, last_norm: norm, dragged: false };
    }

    /// The pixels moved and the step's start, `None` short of a drag.
    fn moved(&mut self, at: (i32, i32), norm: [f32; 2]) -> Option<((i32, i32), [f32; 2])> {
        if !self.down {
            return None;
        }
        let from = if self.dragged {
            (self.last, self.last_norm)
        } else {
            let (dx, dy) = (at.0 - self.origin.0, at.1 - self.origin.1);
            if dx * dx + dy * dy < DRAG_THRESHOLD_SQ {
                return None;
            }
            self.dragged = true;
            (self.origin, self.origin_norm)
        };
        self.last = at;
        self.last_norm = norm;
        Some(((at.0 - from.0.0, at.1 - from.0.1), from.1))
    }
}

#[derive(Debug, Default)]
struct Ui {
    mode: UiMode,
    last_xy: Option<(i32, i32)>,
    lmb: Held,
    mmb: Held,
    rmb: bool,
    xb1: bool,
    xb2: bool,
    pulses: Vec<Pulse>,
    /// The map's last left click that pressed nothing (double click mode):
    /// when and where.
    last_click: Option<(Instant, (i32, i32))>,
    wheel_steps: i32,
    wheel_rest: i32,
    /// The wheel's press: up or down, and since when; then a gap until.
    wheel_now: Option<(bool, Instant)>,
    wheel_free_at: Option<Instant>,
}

static UI: Mutex<Ui> = Mutex::new(Ui {
    mode: UiMode::None,
    last_xy: None,
    lmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    mmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    rmb: false,
    xb1: false,
    xb2: false,
    pulses: Vec::new(),
    last_click: None,
    wheel_steps: 0,
    wheel_rest: 0,
    wheel_now: None,
    wheel_free_at: None,
});

impl Ui {
    fn poll_buttons(&mut self, buttons_held: u32) {
        let held = |vk: u32| buttons_held & (1 << vk) != 0;
        // A map click is emitted on button-up. The physical poll can see
        // a release before the window receives that message (#218,
        // @hodenbaer in #1201). Use the message order for map gestures.
        if self.mode != UiMode::Map && !held(1) {
            self.lmb = Held::default();
        }
        if !held(2) {
            self.rmb = false;
        }
        if !held(5) {
            self.xb1 = false;
        }
        if !held(6) {
            self.xb2 = false;
        }
    }

    fn map_move_buttons(&mut self, wparam: usize) {
        // If a release was lost outside the client area, the next move
        // must not drag the map or finish the old click.
        if wparam & MK_LBUTTON == 0 {
            self.lmb = Held::default();
        }
        if wparam & MK_MBUTTON == 0 {
            self.mmb = Held::default();
        }
    }

    fn note_move_xy(&mut self, x: i32, y: i32) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let (dx, dy) = (x - lx, y - ly);
                if dx * dx + dy * dy >= MAP_CURSOR_ACTIVATE_SQ {
                    self.last_xy = Some((x, y));
                    true
                } else {
                    false
                }
            }
        }
    }

    fn pulse(&mut self, button: u32) {
        self.pulse_at(button, Instant::now());
    }

    fn pulse_at(&mut self, button: u32, now: Instant) {
        self.pulses.retain(|p| p.button != button);
        self.pulses.push(Pulse { button, at: now, polls: 0 });
    }

    /// The pad buttons the pulses press at this poll (each poll counts).
    fn take_pulses(&mut self, now: Instant) -> u32 {
        self.pulses.retain(|p| {
            let age = now.saturating_duration_since(p.at);
            age < PULSE_MAX && (age < PULSE_MIN || p.polls < PULSE_MIN_POLLS)
        });
        self.pulses.iter_mut().fold(0, |v, p| {
            p.polls += 1;
            v | p.button
        })
    }

    /// A left click on the map (no drag) at `at`: A, at once or on the
    /// second click of a double click.
    fn map_left_click(&mut self, at: (i32, i32), now: Instant, mode: MapClick, gap: Duration) {
        if mode == MapClick::Single {
            self.pulse_at(A, now);
            return;
        }
        let second = self.last_click.is_some_and(|(t, (x, y))| {
            let (dx, dy) = (at.0 - x, at.1 - y);
            now.saturating_duration_since(t) <= gap && dx * dx + dy * dy <= DOUBLE_CLICK_SQ
        });
        if second {
            self.last_click = None;
            self.pulse_at(A, now);
        } else {
            self.last_click = Some((now, at));
        }
    }

    /// A left click on the map, by the mode the run asked for.
    fn map_click_now(&mut self, at: (i32, i32)) {
        let mode = map_click();
        let gap = if mode == MapClick::Double { double_click_gap() } else { Duration::ZERO };
        self.map_left_click(at, Instant::now(), mode, gap);
    }

    /// Follows the mode: a new mode starts clean (a button held across
    /// the change is never a click in it).
    fn sync(&mut self, mode: UiMode) {
        if self.mode != mode {
            *self = Ui { mode, ..Default::default() };
            clear_map_inputs();
            if mode != UiMode::Map {
                set_map_cursor_active(false);
            }
        }
    }
}

fn client(hwnd: *mut std::ffi::c_void) -> Option<(i32, i32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain query on a window of this process.
    (unsafe { wm::GetClientRect(hwnd, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right, rect.bottom))
}

fn norm_at(x: i32, y: i32, size: (i32, i32)) -> [f32; 2] {
    [(x as f32 / size.0 as f32).clamp(0.0, 1.0), (y as f32 / size.1 as f32).clamp(0.0, 1.0)]
}

/// The messages the menus do not take while the title is held for its
/// pipelines (`larp_gpu::pipeline::holding_input`): a press or a wheel turn
/// then would queue a pulse, or leave a button held, that presses the title's
/// buttons once the hold ends. A button pressed then is not held after it;
/// its release is still taken.
fn ignored_while_held(message: u32) -> bool {
    matches!(
        message,
        wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN | wm::WM_MOUSEWHEEL
    )
}

/// A window message while the mouse is the menus' (`mode` not `None`):
/// the cursor's position, clicks, drags and the wheel. Returns whether it
/// was taken (the bindings do not see it).
pub(super) fn window_message(mode: UiMode, hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return false;
    }
    if larp_gpu::pipeline::holding_input() && ignored_while_held(message) {
        return true;
    }
    let at = ((lparam & 0xffff) as u16 as i16 as i32, ((lparam >> 16) & 0xffff) as u16 as i16 as i32);
    let size = client(hwnd);
    let norm = size.map_or_else(cursor_norm, |s| norm_at(at.0, at.1, s));
    let place = |norm: [f32; 2]| {
        let moved = cursor_norm() != norm;
        CURSOR_X.store(norm[0].to_bits(), Ordering::Relaxed);
        CURSOR_Y.store(norm[1].to_bits(), Ordering::Relaxed);
        if moved {
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        }
    };
    let map = mode == UiMode::Map;
    match message {
        wm::WM_MOUSEMOVE => {
            if map {
                ui.map_move_buttons(wparam);
                let already_active = map_cursor_active();
                let moved_enough = ui.note_move_xy(at.0, at.1);
                if !already_active && !moved_enough && !ui.lmb.down && !ui.mmb.down {
                    return false;
                }
                if size.is_some() {
                    place(norm);
                }
                set_map_cursor_active(true);
                let step = ui.lmb.moved(at, norm).or_else(|| ui.mmb.moved(at, norm));
                if let Some(((dx, dy), prev)) = step {
                    // A drag between two clicks: they are no double click.
                    ui.last_click = None;
                    let mut drag = lock(&DRAG);
                    match drag.as_mut() {
                        Some(s) => {
                            s.cur_norm = norm;
                            s.dx_px = s.dx_px.saturating_add(dx);
                            s.dy_px = s.dy_px.saturating_add(dy);
                        }
                        None => *drag = Some(DragStep { prev_norm: prev, cur_norm: norm, dx_px: dx, dy_px: dy }),
                    }
                }
            } else if size.is_some() {
                place(norm);
            }
        }
        wm::WM_LBUTTONDOWN => {
            place(norm);
            ui.lmb.press(at, norm);
            if map {
                ui.last_xy = Some(at);
                set_map_cursor_active(true);
            } else {
                ui.pulse(A);
            }
        }
        wm::WM_LBUTTONUP => {
            let origin = ui.lmb.origin;
            if ui.lmb.release() && map {
                ui.map_click_now(origin);
            }
        }
        wm::WM_MBUTTONDOWN if map => {
            place(norm);
            ui.last_xy = Some(at);
            set_map_cursor_active(true);
            ui.mmb.press(at, norm);
        }
        wm::WM_MBUTTONUP if map => {
            if ui.mmb.release() {
                ui.pulse(X);
            }
        }
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP => {}
        wm::WM_RBUTTONDOWN => {
            if map {
                set_map_cursor_active(true);
            }
            ui.rmb = true;
            ui.pulse(B);
        }
        wm::WM_RBUTTONUP => ui.rmb = false,
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let down = message == wm::WM_XBUTTONDOWN;
            let (held, button) =
                if (wparam >> 16) & 0xffff == 2 { (&mut ui.xb2, RIGHT_SHOULDER) } else { (&mut ui.xb1, LEFT_SHOULDER) };
            *held = down;
            if down {
                ui.pulse(button);
            }
        }
        wm::WM_MOUSEWHEEL => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            if map && crate::mouselook::map_zoom_hooked() {
                set_map_cursor_active(true);
                ZOOM_WHEEL.fetch_add(delta, Ordering::Relaxed);
            } else {
                ui.wheel_rest += delta;
                let notches = ui.wheel_rest / 120;
                ui.wheel_rest %= 120;
                ui.wheel_steps = (ui.wheel_steps + notches).clamp(-16, 16);
            }
        }
        _ => return false,
    }
    true
}

/// The pad the mouse makes on the menus now; `buttons` the mouse buttons
/// held now (bits by virtual key, as `GetAsyncKeyState` has them), so a
/// release the window missed lets go.
pub(super) fn pad(mode: UiMode, buttons_held: u32) -> PadState {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return PadState::default();
    }
    ui.poll_buttons(buttons_held);
    let now = Instant::now();
    let mut buttons = ui.take_pulses(now);
    if mode == UiMode::Menu && ui.lmb.down {
        buttons |= A;
    }
    if ui.rmb {
        buttons |= B;
    }
    if ui.xb1 {
        buttons |= LEFT_SHOULDER;
    }
    if ui.xb2 {
        buttons |= RIGHT_SHOULDER;
    }
    // The wheel: one press per notch, a gap between.
    if let Some((_, since)) = ui.wheel_now
        && now.duration_since(since) >= WHEEL_PULSE
    {
        ui.wheel_now = None;
        ui.wheel_free_at = Some(now + WHEEL_GAP);
    }
    if ui.wheel_now.is_none() && ui.wheel_steps != 0 && ui.wheel_free_at.is_none_or(|t| now >= t) {
        let up = ui.wheel_steps > 0;
        ui.wheel_steps -= if up { 1 } else { -1 };
        ui.wheel_now = Some((up, now));
    }
    let mut pad = PadState { buttons, ..Default::default() };
    if let Some((up, _)) = ui.wheel_now {
        match mode {
            UiMode::Menu => pad.buttons |= if up { UP } else { DOWN },
            // The map without the zoom hook: the triggers zoom.
            _ => {
                if up {
                    pad.right_trigger = 1.0;
                } else {
                    pad.left_trigger = 1.0;
                }
            }
        }
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_before_the_map_receives_button_up_must_not_lose_the_click() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        // The poll sees the physical release before Windows dispatches either up message.
        ui.poll_buttons(0);
        assert!(ui.lmb.release());
        assert!(ui.mmb.release());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn queued_drag_and_missed_release_do_not_set_waypoints() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        ui.map_move_buttons(MK_LBUTTON);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_some());
        assert!(!ui.lmb.release());

        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        ui.map_move_buttons(0);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(ui.mmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn menu_hold_still_ends_even_when_button_up_is_lost() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        assert!(!ui.lmb.down);
    }

    #[test]
    fn presses_and_the_wheel_wait_out_the_pipeline_hold_but_releases_do_not() {
        for down in [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN, wm::WM_MOUSEWHEEL] {
            assert!(ignored_while_held(down));
        }
        for other in [wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_MBUTTONUP, wm::WM_XBUTTONUP, wm::WM_MOUSEMOVE] {
            assert!(!ignored_while_held(other));
        }
    }

    #[test]
    fn stationary_mouse_does_not_steal_map_cursor_and_pad_yields_it_back() {
        let mut ui = Ui::default();
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(501, 300));
        assert!(ui.note_move_xy(503, 300));

        set_map_cursor_active(true);
        ZOOM_WHEEL.store(120, Ordering::Relaxed);
        on_pad_activity();
        assert!(!map_cursor_active());
        assert_eq!(ZOOM_WHEEL.load(Ordering::Relaxed), 0);

        // The touchpad is the pad's own: it takes the cursor from the mouse
        // without moving it, and the pad's input does not drop its gesture.
        let cursor = cursor_norm();
        set_map_cursor_active(true);
        let now = Instant::now();
        touch_map([0.25, 0.0], 30, now);
        assert!(!map_cursor_active());
        assert_eq!(cursor_norm(), cursor);
        on_pad_activity();
        let (drag, zoom) = take_touch_map();
        assert_eq!((drag.map(|d| d.dx_px), zoom), (Some(320), 30));
        assert_eq!(take_touch_map(), (None, 0));
        touch_map([0.25, 0.0], 30, now);
        clear_map_inputs();
        assert_eq!(take_touch_map(), (None, 0));
    }

    #[test]
    fn the_touchpad_s_pan_is_a_drag_about_the_middle_within_the_map() {
        let mut touch = TouchMap::default();
        let now = Instant::now();
        assert_eq!(touch.take(now), (None, 0));
        // Several reports of the pad between two frames of the map add up.
        touch.report([0.125, -0.0625], 30, 1.0, now);
        touch.report([0.125, -0.0625], -10, 1.0, now);
        touch.report([f32::NAN, 0.1], 0, 1.0, now);
        let (step, zoom) = touch.take(now);
        let step = step.unwrap();
        assert_eq!(zoom, 20);
        assert_eq!((step.prev_norm, step.cur_norm), ([0.375, 0.5625], [0.625, 0.4375]));
        assert_eq!((step.dx_px, step.dy_px), (320, -90));
        // However far the finger went, both ends stay where the map's ray
        // cast takes them (`mouselook::drag_world_delta`).
        for far in [[10.0, -10.0], [-20.0, 20.0]] {
            touch.report(far, 0, 1.0, now);
            let step = touch.take(now).0.unwrap();
            for [x, y] in [step.prev_norm, step.cur_norm] {
                assert!((0.02..=0.98).contains(&x) && (0.12..=0.98).contains(&y), "{x} {y}");
            }
        }
    }

    #[test]
    fn the_touchpad_s_speed_scales_the_pan_and_the_zoom() {
        let speeds = [
            (None, 1.0),
            (Some("1.50"), 1.5),
            (Some(" 0.25 "), 0.25),
            (Some("0"), 0.25),
            (Some("9"), 3.0),
            (Some("NaN"), 1.0),
            (Some("inf"), 1.0),
            (Some("fast"), 1.0),
            (Some(""), 1.0),
        ];
        for (raw, speed) in speeds {
            assert_eq!(touch_speed(raw), speed, "{raw:?}");
        }
        let mut touch = TouchMap::default();
        let now = Instant::now();
        touch.report([0.125, 0.0], 40, 2.0, now);
        let (step, zoom) = touch.take(now);
        assert_eq!((step.unwrap().dx_px, zoom), (320, 80));
        // A slow zoom loses nothing to the rounding.
        let mut slow = 0;
        for _ in 0..8 {
            touch.report([0.0; 2], 5, 0.25, now);
            slow += touch.take(now).1;
        }
        assert_eq!(slow, 10);
    }

    /// The map's motion frame by frame (16 ms, in shares of the screen, until
    /// well after the last report) of a finger moving evenly, one hundredth
    /// of the screen per millisecond, down since the first report: each of
    /// `reports` is made at its second number and arrives at its first (ms).
    fn frames(reports: &[(u64, u64)]) -> Vec<f32> {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut touch = TouchMap::default();
        let mut out = Vec::new();
        let mut finger = 0;
        for ms in 0..=reports.last().unwrap().0 + 200 {
            for &(_, made) in reports.iter().filter(|(arrives, _)| *arrives == ms) {
                touch.report([(made - finger) as f32 * 0.01, 0.0], 0, 1.0, at(ms));
                finger = made;
            }
            if ms % 16 == 5 {
                let step = touch.take(at(ms)).0;
                out.push(step.map_or(0.0, |s| s.cur_norm[0] - s.prev_norm[0]));
            }
        }
        out
    }

    #[test]
    fn a_slow_link_s_motion_is_spread_over_the_map_s_frames() {
        // Bluetooth at 33 reports a second: every frame moves, and evenly.
        let every = |gap: u64, n: u64| (0..=n).map(|i| (i * gap, i * gap)).collect::<Vec<_>>();
        let slow = frames(&every(30, 20));
        let steady = &slow[5..36];
        for step in steady {
            assert!((step - 0.16).abs() < 0.01, "{steady:?}");
        }
        // Every other report held back, two at once: no frame without motion.
        let held: Vec<_> = (0..=20u64).map(|i| ((i + i % 2) * 30, i * 30)).collect();
        let held = frames(&held);
        for step in &held[9..36] {
            assert!((0.08..0.32).contains(step), "{held:?}");
        }
        // USB: what the frame's reports brought, at once.
        let fast = frames(&every(4, 100));
        for (frame, moved) in [(0, 0.04), (1, 0.16), (3, 0.16)] {
            assert!((fast[frame] - moved).abs() < 1e-3, "{fast:?}");
        }
        // Nothing is lost or added, and the map stops with the finger.
        for (steps, moved) in [(slow, 6.0), (held, 6.0), (fast, 4.0)] {
            assert!((steps.iter().sum::<f32>() - moved).abs() < 1e-2, "{steps:?}");
            assert_eq!(steps[steps.len() - 3..], [0.0; 3]);
        }
    }

    #[test]
    fn the_link_s_pace_follows_the_pad_and_outlives_a_lost_report() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut touch = TouchMap::default();
        let mut pace = |ms: u64| {
            touch.report([0.0; 2], 0, 1.0, at(ms));
            touch.gap.as_millis()
        };
        // Bluetooth, a lost report, two at once, a pause, then the cable.
        let reports = [0, 30, 60, 120, 150, 151, 180, 5000, 9000, 9004, 9008, 9012, 9016];
        assert_eq!(reports.map(&mut pace), [0, 30, 30, 60, 30, 30, 29, 29, 29, 29, 29, 29, 0]);
    }

    #[test]
    fn a_report_older_than_the_map_s_last_frame_breaks_nothing() {
        let start = Instant::now();
        let at = |us: u64| start + Duration::from_micros(us);
        let mut touch = TouchMap::default();
        touch.report([0.0; 2], 0, 1.0, at(0));
        touch.report([0.125, 0.0], 20, 1.0, at(30_000));
        // The map's frame comes between the reader's clock and its lock.
        assert_eq!(touch.take(at(60_001)).0.unwrap().dx_px, 160);
        touch.report([0.125, 0.0], 20, 1.0, at(59_999));
        assert!(touch.ready.iter().chain(&touch.queued).all(|v| v.is_finite()), "{touch:?}");
        let (step, zoom) = touch.take(at(120_000));
        assert_eq!((step.unwrap().dx_px, zoom), (160, 20));
    }

    const GAP: Duration = Duration::from_millis(500);

    #[test]
    fn a_pulse_lasts_two_polls_even_when_frames_are_long() {
        let mut ui = Ui::default();
        let t0 = Instant::now();
        ui.pulse_at(A, t0);
        // Polls 70 ms apart: past the 60 ms minimum, still two polls.
        assert_eq!(ui.take_pulses(t0 + Duration::from_millis(1)), A);
        assert_eq!(ui.take_pulses(t0 + Duration::from_millis(71)), A);
        assert_eq!(ui.take_pulses(t0 + Duration::from_millis(141)), 0);
        // One poll that comes past the most: gone.
        ui.pulse_at(B, t0);
        assert_eq!(ui.take_pulses(t0 + PULSE_MAX), 0);
        // Many fast polls: held for the minimum time.
        ui.pulse_at(X, t0);
        for ms in [0u64, 10, 20, 30, 40, 50] {
            assert_eq!(ui.take_pulses(t0 + Duration::from_millis(ms)), X, "{ms} ms");
        }
        assert_eq!(ui.take_pulses(t0 + Duration::from_millis(61)), 0);
    }

    #[test]
    fn one_click_on_the_map_marks_nothing_and_a_double_click_marks() {
        let mut ui = Ui::default();
        let t0 = Instant::now();
        ui.map_left_click((400, 300), t0, MapClick::Double, GAP);
        assert_eq!(ui.take_pulses(t0), 0, "one click is no waypoint");
        ui.map_left_click((404, 303), t0 + Duration::from_millis(250), MapClick::Double, GAP);
        assert_eq!(ui.take_pulses(t0 + Duration::from_millis(251)), A);
        // A third click starts a new pair.
        let t1 = t0 + Duration::from_millis(400);
        ui.pulses.clear();
        ui.map_left_click((404, 303), t1, MapClick::Double, GAP);
        assert_eq!(ui.take_pulses(t1), 0);
    }

    #[test]
    fn slow_or_far_apart_clicks_are_no_double_click() {
        let mut ui = Ui::default();
        let t0 = Instant::now();
        ui.map_left_click((400, 300), t0, MapClick::Double, GAP);
        ui.map_left_click((400, 300), t0 + GAP + Duration::from_millis(1), MapClick::Double, GAP);
        assert_eq!(ui.take_pulses(t0 + GAP + Duration::from_millis(2)), 0, "too slow");
        let t1 = t0 + GAP + Duration::from_millis(100);
        ui.map_left_click((460, 300), t1, MapClick::Double, GAP);
        assert_eq!(ui.take_pulses(t1), 0, "too far");
    }

    #[test]
    fn single_click_mode_marks_at_once() {
        let mut ui = Ui::default();
        let t0 = Instant::now();
        ui.map_left_click((400, 300), t0, MapClick::Single, GAP);
        assert_eq!(ui.take_pulses(t0), A);
    }
}
