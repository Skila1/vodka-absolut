//! Xbox Impulse Triggers (`LARP_XBOX_TRIGGERS`): the title's trigger effects
//! on the trigger motors of an Xbox One or Series pad.
//!
//! The Xbox build makes the same L2 and R2 effects as the PS5 build, then
//! drops them: its pad code (`0x140c16250`) takes targets 0 and 1 only, the
//! body motors, and the levels it hands GameInput's `SetRumble` for the two
//! trigger motors are always 0 (`0x1407a45d4`). The effects are taken where
//! the DualSense's are (`playstation::apply_hook`). These motors shake and
//! cannot push back, so resistance becomes vibration that follows the pull;
//! that mapping is from larpcity/larp#2421, by ReaperOQ.
//!
//! The levels go to Windows' own driver of the pad, in the message XInput
//! sends it ([`SET_STATE`]). XInput always leaves the two trigger levels in it
//! at 0, and SDL reports no trigger motors for a pad it reads through XInput (a
//! Series pad over Bluetooth). Windows.Gaming.Input sends all four, but drops
//! them without an error until it has seen the window come to the front, which
//! took it over ten seconds in a test. One message sets all four motors, so
//! while a pad is driven here its body motors are too.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, TryLockError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::core::GUID;

use super::playstation::{self, Trigger};
use super::ps5_trigger::Intensity;

/// The device interface of every pad XInput reads (`GUID_DEVINTERFACE_XUSB`).
const XUSB: GUID = GUID::from_u128(0xec87f1e3_c13b_4100_b5f7_8b84d54260cb);
/// Asks the driver about the pad: 12 bytes, its vendor and product at 8 and 10.
const GET_INFORMATION: u32 = 0x8000_6000;
/// Sets the pad's motors; the message is [`message`]'s.
const SET_STATE: u32 = 0x8000_A010;

/// How often the pads are looked for while not all are found.
const LOOK: Duration = Duration::from_secs(1);
/// The least time between two writes: the pull changes the levels at every
/// poll, faster than a Bluetooth pad takes reports.
const WRITE: Duration = Duration::from_millis(16);
/// Levels held are sent again this often, as SDL's rumble is.
const RESEND: Duration = Duration::from_secs(1);

/// The motors' levels: body low and high frequency, left and right trigger.
type Levels = [u8; 4];

/// `LARP_XBOX_TRIGGERS`: `weak`, `medium` or `strong`; off without it.
fn intensity() -> Intensity {
    static SETTING: LazyLock<Intensity> = LazyLock::new(|| {
        match larp_core::switch::word("LARP_XBOX_TRIGGERS", &["off", "weak", "medium", "strong"]) {
            None => Intensity::Off,
            word => Intensity::parse(word),
        }
    });
    *SETTING
}

/// Whether the setting is on, whatever pads there are.
pub(super) fn wanted() -> bool {
    intensity() != Intensity::Off
}

/// A pad is driven here now, so the title's effects are to be taken.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The process is ending: the motors stay still.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

static MOTORS: Mutex<Motors> = Mutex::new(Motors {
    pads: Vec::new(),
    looked: None,
    counted: (0, 0),
    sent: None,
});

struct Motors {
    /// The pads with trigger motors.
    pads: Vec<Pad>,
    looked: Option<Instant>,
    /// The host's pads and [`Motors::pads`] at the last change, for the log.
    counted: (usize, usize),
    /// The levels set last, and when.
    sent: Option<(Levels, Instant)>,
}

/// Sets all four motors: the `body` speeds the title asked for and what its
/// trigger effects give with the triggers pulled to `pulls`. `host_pads`: how
/// many of the pads that are to rumble may have trigger motors. [`active`]
/// tells whether they are driven here; else they are the source's to rumble.
/// Called by the rumble thread alone.
pub(super) fn drive(host_pads: usize, body: (u16, u16), pulls: [f32; 2]) {
    if !wanted() {
        return;
    }
    let mut motors = super::lock(&MOTORS);
    if STOPPED.load(Ordering::Acquire) {
        return;
    }
    if host_pads != 0 && host_pads != motors.pads.len() && motors.looked.is_none_or(|at| at.elapsed() >= LOOK) {
        motors.look(host_pads);
    }
    // A pad found here cannot be matched to one of the source's slots, so all
    // of them are driven or, when the counts differ, none.
    let drives = host_pads != 0 && host_pads == motors.pads.len();
    if ACTIVE.swap(drives, Ordering::AcqRel) != drives {
        playstation::pads_changed();
        if !drives {
            motors.set([0; 4]);
        }
        motors.sent = None;
    }
    if !drives {
        return;
    }
    let effects = playstation::title_effects(intensity());
    let trigger = |effect, pull| (level(effect, pull) * 255.0).round() as u8;
    let wanted = [
        (body.0 >> 8) as u8,
        (body.1 >> 8) as u8,
        trigger(&effects.left, pulls[0]),
        trigger(&effects.right, pulls[1]),
    ];
    let due = match motors.sent {
        None => true,
        Some((sent, at)) if sent != wanted => at.elapsed() >= WRITE,
        Some((sent, at)) => sent != [0; 4] && at.elapsed() >= RESEND,
    };
    if due {
        motors.set(wanted);
    }
}

/// Stills the motors for good, before the process ends. Safe from any exit
/// path, more than once.
pub(super) fn stop() {
    STOPPED.store(true, Ordering::Release);
    if !wanted() {
        return;
    }
    // The rumble thread holds the lock for a write at most; it may also be
    // the one that is ending the process.
    for _ in 0..50 {
        match MOTORS.try_lock() {
            Ok(mut motors) => return motors.set([0; 4]),
            Err(TryLockError::Poisoned(motors)) => return motors.into_inner().set([0; 4]),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

impl Motors {
    fn set(&mut self, levels: Levels) {
        // A pad that refuses is let go, and the source rumbles again unless
        // the next look finds it back.
        self.pads.retain(|pad| pad.set(levels));
        self.sent = Some((levels, Instant::now()));
    }

    /// Finds the pads with trigger motors.
    fn look(&mut self, host_pads: usize) {
        self.looked = Some(Instant::now());
        self.pads = playstation::device_paths(&XUSB)
            .iter()
            .filter_map(|path| Pad::open(path))
            .filter(|pad| pad.ids().is_some_and(|(vendor, product)| has_trigger_motors(vendor, product)))
            .collect();
        let counted = (host_pads, self.pads.len());
        if std::mem::replace(&mut self.counted, counted) != counted {
            tracing::info!(
                host_pads,
                with_trigger_motors = counted.1,
                driven = host_pads != 0 && host_pads == counted.1,
                "Xbox Impulse Triggers: pads"
            );
        }
    }
}

/// An open pad of Windows' driver.
struct Pad(HANDLE);

// SAFETY: a file handle, which any thread may use.
unsafe impl Send for Pad {}

impl Drop for Pad {
    fn drop(&mut self) {
        // SAFETY: opened by [`Pad::open`], closed once.
        unsafe { CloseHandle(self.0) };
    }
}

impl Pad {
    fn open(path: &[u16]) -> Option<Pad> {
        let name: Vec<u16> = path.iter().copied().chain([0]).collect();
        // SAFETY: a terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        (handle != INVALID_HANDLE_VALUE).then_some(Pad(handle))
    }

    /// The bytes the driver answered `code` with; `None` when it refused.
    fn ask(&self, code: u32, input: &[u8], output: &mut [u8]) -> Option<usize> {
        let mut got = 0;
        // SAFETY: an open device and buffers of the sizes given.
        let done = unsafe {
            DeviceIoControl(
                self.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut got,
                null_mut(),
            )
        };
        (done != 0).then_some(got as usize)
    }

    /// The vendor and product.
    fn ids(&self) -> Option<(u16, u16)> {
        let mut info = [0; 12];
        let whole = self.ask(GET_INFORMATION, &[], &mut info)? == info.len();
        let word = |at| u16::from_le_bytes([info[at], info[at + 1]]);
        whole.then(|| (word(8), word(10)))
    }

    /// Whether the driver took the levels.
    fn set(&self, levels: Levels) -> bool {
        self.ask(SET_STATE, &message(levels), &mut []).is_some()
    }
}

/// The driver's message that sets the motors to `levels` (what XInput and
/// Windows.Gaming.Input send it).
fn message([low, high, left, right]: Levels) -> [u8; 9] {
    // The pad's index on its device, its light (unused), the body motors; 2:
    // the motors are set; two bytes always 1; the trigger motors.
    [0, 0, low, high, 2, 1, 1, left, right]
}

/// Whether a pad of XInput's has trigger motors: all but the Xbox 360's, and
/// the virtual pads that stand for one (DS4Windows, ViGEm).
fn has_trigger_motors(vendor: u16, product: u16) -> bool {
    vendor != 0x045E || !matches!(product, 0x028E | 0x028F | 0x0291 | 0x02A0 | 0x02A1 | 0x0719)
}

/// A trigger motor's level, 0 to 1, for DualSense effect `effect` with the
/// trigger pulled to `pull` (0 to 1).
fn level(effect: &Trigger, pull: f32) -> f32 {
    let at = pull.clamp(0.0, 1.0) * 10.0;
    let active = u16::from_le_bytes([effect[1], effect[2]]);
    let forces = u32::from_le_bytes([effect[3], effect[4], effect[5], effect[6]]);
    // A zone's strength, 0 to 8.
    let zone = |i: usize| match active >> i & 1 {
        0 => 0.0,
        _ => (forces >> (3 * i) & 7) as f32 + 1.0,
    };
    let strength = match effect[0] {
        // Vibration: the zone the trigger is in.
        0x26 => zone((at as usize).min(9)),
        // Resistance: blended between zones, and none at rest.
        0x21 => {
            let at = (at - 0.5).max(0.0);
            let (from, to) = (zone(at as usize), zone((at as usize + 1).min(9)));
            (from + (to - from) * at.fract()) * (at * 2.0).min(1.0)
        }
        // A gun's trigger: between the start and the break, soft at both.
        0x25 => {
            let (start, end) = (active.trailing_zeros() as f32, active.checked_ilog2().unwrap_or(0) as f32);
            ((effect[3] & 7) as f32 + 1.0) * ((at - start).min(end - at) * 2.0).clamp(0.0, 1.0)
        }
        _ => 0.0,
    };
    strength / 8.0
}

#[cfg(test)]
mod tests {
    use super::super::ps5_trigger::{Trigger as Effect, encode};
    use super::*;

    fn at(effect: Effect, pull: f32) -> f32 {
        level(&encode(effect), pull)
    }

    #[test]
    fn vibration_has_the_strength_of_the_zone_the_trigger_is_in() {
        let gun = Effect::Vibration { position: 4, amplitude: 8, frequency: 30 };
        assert_eq!(at(gun, 0.39), 0.0);
        assert_eq!(at(gun, 0.41), 1.0);
        assert_eq!(at(gun, 1.0), 1.0);
        let zones = Effect::MultiVibration { frequency: 45, amplitudes: [0, 0, 0, 0, 0, 4, 0, 0, 0, 8] };
        assert_eq!(at(zones, 0.55), 0.5);
        assert_eq!(at(zones, 0.65), 0.0);
        // The pad's own rule: no frequency, no vibration.
        assert_eq!(at(Effect::Vibration { position: 0, amplitude: 8, frequency: 0 }, 1.0), 0.0);
    }

    #[test]
    fn resistance_is_still_at_rest_and_rises_with_the_pull() {
        // The throttle's notch: one bump at 70 % of the pull.
        let notch = Effect::MultiFeedback([0, 0, 0, 0, 0, 0, 0, 4, 0, 0]);
        assert_eq!(at(notch, 0.0), 0.0);
        assert_eq!(at(notch, 0.5), 0.0);
        assert_eq!(at(notch, 0.75), 0.5);
        assert_eq!(at(notch, 1.0), 0.0);
        let brake = Effect::Feedback { position: 0, strength: 8 };
        assert_eq!(at(brake, 0.04), 0.0);
        assert!((0.1..0.9).contains(&at(brake, 0.07)));
        assert_eq!(at(brake, 1.0), 1.0);
    }

    #[test]
    fn a_weapon_shakes_up_to_the_break_only() {
        let weapon = Effect::Weapon { start: 3, end: 6, strength: 8 };
        assert_eq!(at(weapon, 0.3), 0.0);
        assert_eq!(at(weapon, 0.45), 1.0);
        assert_eq!(at(weapon, 0.6), 0.0);
        assert_eq!(at(weapon, 1.0), 0.0);
    }

    #[test]
    fn a_released_trigger_is_still_wherever_it_is() {
        for pull in [0.0, 0.5, 1.0, 2.0, -1.0] {
            assert_eq!(at(Effect::Off, pull), 0.0);
            assert_eq!(level(&[0; 11], pull), 0.0);
        }
    }

    #[test]
    fn only_xbox_360_pads_lack_trigger_motors() {
        assert!(has_trigger_motors(0x045E, 0x0B13)); // Series, Bluetooth
        assert!(has_trigger_motors(0x045E, 0x0B12)); // Series, USB
        assert!(has_trigger_motors(0x045E, 0x02EA)); // One S
        assert!(has_trigger_motors(0x20D6, 0x2009)); // a licensed pad
        assert!(!has_trigger_motors(0x045E, 0x028E)); // 360, ViGEm
        assert!(!has_trigger_motors(0x045E, 0x02A1)); // 360 wireless
    }

    #[test]
    fn the_message_carries_the_triggers_after_the_body() {
        assert_eq!(message([0x80, 0x40, 0x20, 0x10]), [0, 0, 0x80, 0x40, 2, 1, 1, 0x20, 0x10]);
    }
}
