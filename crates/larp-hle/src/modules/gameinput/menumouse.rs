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

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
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

fn clear_map_inputs() {
    ZOOM_WHEEL.store(0, Ordering::Relaxed);
    *lock(&DRAG) = None;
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
            let was = std::mem::take(&mut ui.lmb);
            if map && was.down && !was.dragged {
                ui.map_click_now(was.origin);
            }
        }
        wm::WM_MBUTTONDOWN if map => {
            place(norm);
            ui.last_xy = Some(at);
            set_map_cursor_active(true);
            ui.mmb.press(at, norm);
        }
        wm::WM_MBUTTONUP if map => {
            let was = std::mem::take(&mut ui.mmb);
            if was.down && !was.dragged {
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
    let held = |vk: u32| buttons_held & (1 << vk) != 0;
    // A button the system has let go of but whose button-up the window has
    // not seen yet (the key state changes before the message is taken): on
    // the map, a press that did not drag is a click now, as the button-up
    // would have made it; its button-up then finds nothing held.
    let map = mode == UiMode::Map;
    if !held(1) {
        let was = std::mem::take(&mut ui.lmb);
        if map && was.down && !was.dragged {
            ui.map_click_now(was.origin);
        }
    }
    if !held(2) {
        ui.rmb = false;
    }
    if !held(4) {
        let was = std::mem::take(&mut ui.mmb);
        if map && was.down && !was.dragged {
            ui.pulse(X);
        }
    }
    if !held(5) {
        ui.xb1 = false;
    }
    if !held(6) {
        ui.xb2 = false;
    }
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
