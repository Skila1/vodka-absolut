//! Native physical controller calibration, ported from the LarpCity implementation.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{PadState, lock};

pub(crate) struct Setting {
    pub(crate) key: &'static str,
    pub(crate) label: &'static str,
    pub(crate) max: u8,
}

impl Setting {
    pub(crate) fn parse(&self, value: &str) -> Option<u8> {
        value.parse().ok().filter(|&value| value <= self.max)
    }
}

pub(crate) const SETTINGS: [Setting; 8] = [
    Setting {
        key: "left_stick_inner_deadzone",
        label: "Left stick inner",
        max: 40,
    },
    Setting {
        key: "left_stick_outer_deadzone",
        label: "Left stick outer",
        max: 30,
    },
    Setting {
        key: "right_stick_inner_deadzone",
        label: "Right stick inner",
        max: 40,
    },
    Setting {
        key: "right_stick_outer_deadzone",
        label: "Right stick outer",
        max: 30,
    },
    Setting {
        key: "left_trigger_inner_deadzone",
        label: "Left trigger inner",
        max: 40,
    },
    Setting {
        key: "left_trigger_outer_deadzone",
        label: "Left trigger outer",
        max: 30,
    },
    Setting {
        key: "right_trigger_inner_deadzone",
        label: "Right trigger inner",
        max: 40,
    },
    Setting {
        key: "right_trigger_outer_deadzone",
        label: "Right trigger outer",
        max: 30,
    },
];

type Values = [u8; SETTINGS.len()];

fn parse(text: &str) -> Values {
    let mut values = [0; SETTINGS.len()];
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.split_once([';', '#']).map_or(line, |(before, _)| before);
        let Some((key, value)) = line.split_once('=') else { continue };
        if let Some(i) = SETTINGS.iter().position(|setting| setting.key == key.trim()) {
            values[i] = SETTINGS[i].parse(value.trim()).unwrap_or_default();
        }
    }
    values
}

fn write_values(path: &Path, values: Values) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("missing calibration directory"))?;
    std::fs::create_dir_all(parent)?;
    let temp = path.with_extension(format!("ini.{}.new", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| {
        for (setting, value) in SETTINGS.iter().zip(values) {
            writeln!(file, "{} = {value}", setting.key)?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

struct Preferences {
    path: Option<PathBuf>,
    values: AtomicU64,
    writing: Mutex<()>,
}

impl Preferences {
    fn open(path: Option<PathBuf>) -> Self {
        let values = match path.as_deref().map(std::fs::read_to_string) {
            Some(Ok(text)) => parse(&text),
            Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(%e, "controller calibration settings could not be read");
                Values::default()
            }
            _ => Values::default(),
        };
        Self { path, values: AtomicU64::new(u64::from_le_bytes(values)), writing: Mutex::new(()) }
    }

    fn values(&self) -> Values {
        self.values.load(Ordering::Relaxed).to_le_bytes()
    }

    fn change(&self, edit: impl FnOnce(&mut Values)) -> io::Result<()> {
        let _guard = lock(&self.writing);
        let previous = self.values();
        let mut next = previous;
        edit(&mut next);
        if next == previous {
            return Ok(());
        }
        let path = self.path.as_deref().ok_or_else(|| io::Error::other("APPDATA is unavailable"))?;
        write_values(path, next)?;
        self.values.store(u64::from_le_bytes(next), Ordering::Relaxed);
        Ok(())
    }

    fn adjust(&self, index: usize, delta: i8) -> io::Result<()> {
        self.change(|values| {
            values[index] = values[index].saturating_add_signed(delta).min(SETTINGS[index].max);
        })
    }
}

static PREFERENCES: LazyLock<Preferences> = LazyLock::new(|| {
    let path = std::env::var_os("APPDATA").filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(p).join("app.skuza.vodka").join("controller-calibration.ini"));
    let preferences = Preferences::open(path);
    tracing::info!(values = ?preferences.values(), "vodka-controller-calibration-v1");
    preferences
});

pub(crate) fn values() -> Values { PREFERENCES.values() }

pub(crate) fn adjust(index: usize, delta: i8) -> io::Result<()> {
    PREFERENCES.adjust(index, delta)
}

pub(crate) fn reset() -> io::Result<()> {
    PREFERENCES.change(|values| *values = Values::default())
}

#[derive(Clone, Copy)]
struct Deadzone {
    inner: u8,
    outer: u8,
}

impl Deadzone {
    fn rescale(self, value: f32) -> f32 {
        let start = f32::from(self.inner) / 100.0;
        let end = f32::from(100 - self.outer) / 100.0;
        ((value - start) / (end - start)).clamp(0.0, 1.0)
    }

    fn trigger(self, value: f32) -> f32 {
        if self.inner == 0 && self.outer == 0 {
            value
        } else {
            self.rescale(value)
        }
    }

    fn stick(self, x: f32, y: f32) -> (f32, f32) {
        if self.inner == 0 && self.outer == 0 {
            return (x, y);
        }
        let magnitude = x.hypot(y);
        if magnitude == 0.0 {
            return (0.0, 0.0);
        }
        let scale = self.rescale(magnitude) / magnitude;
        (x * scale, y * scale)
    }
}

pub(super) fn correct(
    mut pad: PadState,
    [li, lo, ri, ro, lti, lto, rti, rto]: [u8; SETTINGS.len()],
) -> PadState {
    (pad.left_x, pad.left_y) = Deadzone {
        inner: li,
        outer: lo,
    }
    .stick(pad.left_x, pad.left_y);
    (pad.right_x, pad.right_y) = Deadzone {
        inner: ri,
        outer: ro,
    }
    .stick(pad.right_x, pad.right_y);
    pad.left_trigger = Deadzone {
        inner: lti,
        outer: lto,
    }
    .trigger(pad.left_trigger);
    pad.right_trigger = Deadzone {
        inner: rti,
        outer: rto,
    }
    .trigger(pad.right_trigger);
    pad
}

/// Axes as whole percentages for the F10 live display.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sample {
    /// Host slot, or None for native PlayStation HID input.
    pub(crate) slot: Option<usize>,
    pub(crate) raw: [i16; 6],
    pub(crate) corrected: [i16; 6],
}

impl Sample {
    pub(super) fn new(slot: Option<usize>, raw: PadState, corrected: PadState) -> Self {
        Self { slot, raw: percentages(raw), corrected: percentages(corrected) }
    }
}

static MONITOR: AtomicBool = AtomicBool::new(false);
static SAMPLE: Mutex<Option<Sample>> = Mutex::new(None);

pub(crate) fn monitoring() -> bool {
    MONITOR.load(Ordering::Relaxed)
}

pub(crate) fn set_monitor(on: bool) {
    if MONITOR.swap(on, Ordering::Relaxed) != on {
        *lock(&SAMPLE) = None;
    }
}

pub(crate) fn sample() -> Option<Sample> {
    *lock(&SAMPLE)
}

fn percentages(pad: PadState) -> [i16; 6] {
    [
        pad.left_x,
        pad.left_y,
        pad.right_x,
        pad.right_y,
        pad.left_trigger,
        pad.right_trigger,
    ]
    .map(|v| (v * 100.0).round() as i16)
}

pub(super) fn publish(sample: Option<Sample>) {
    let mut current = lock(&SAMPLE);
    if monitoring() {
        *current = sample;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn zero_deadzone_preserves_raw_axes_including_over_unit_diagonals() {
        let raw = PadState {
            buttons: 7,
            left_x: 1.0,
            left_y: -1.0,
            right_x: -0.07,
            right_y: 0.03,
            left_trigger: 0.04,
            right_trigger: 1.0,
        };
        assert_eq!(correct(raw, [0; 8]), raw);
    }

    #[test]
    fn radial_inner_deadzone_suppresses_center_drift_and_rescales() {
        let dz = Deadzone {
            inner: 12,
            outer: 0,
        };
        assert_eq!(dz.stick(0.0, 0.0), (0.0, 0.0));
        assert_eq!(dz.stick(0.08, -0.08), (0.0, 0.0));
        assert_eq!(dz.stick(0.12, 0.0), (0.0, 0.0));
        assert!(dz.stick(0.1201, 0.0).0 > 0.0);
        let (x, y) = dz.stick(-0.15, 0.20);
        near(x.hypot(y), (0.25 - 0.12) / 0.88);
        near(x / y, -0.75);
    }

    #[test]
    fn diagonal_keeps_direction_and_saturates_at_unit_magnitude() {
        let dz = Deadzone {
            inner: 10,
            outer: 20,
        };
        let (x, y) = dz.stick(-0.3, -0.4);
        near(x / y, 0.75);
        near(x.hypot(y), 4.0 / 7.0);
        for (x, y) in [(0.8, 0.0), (0.65, 0.65), (-1.0, -1.0)] {
            let (out_x, out_y) = dz.stick(x, y);
            near(out_x.hypot(out_y), 1.0);
            near(x * out_y, y * out_x);
        }
        assert!(dz.stick(0.7999, 0.0).0 < 1.0);
    }

    #[test]
    fn triggers_rescale_independently_and_reach_full_output_early() {
        let raw = PadState {
            buttons: 7,
            left_x: 1.0,
            right_y: -1.0,
            left_trigger: 0.49,
            right_trigger: 0.8,
            ..Default::default()
        };
        let pad = correct(raw, [12, 0, 15, 0, 8, 10, 20, 20]);
        near(pad.left_trigger, 0.5);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.left_x, 1.0);
        assert_eq!(pad.right_y, -1.0);
        assert_eq!(pad.buttons, raw.buttons);
        let dz = Deadzone {
            inner: 40,
            outer: 30,
        };
        assert_eq!(dz.trigger(0.1), 0.0);
        assert_eq!(dz.trigger(0.4), 0.0);
        assert!(dz.trigger(0.4001) > 0.0);
        assert!(dz.trigger(0.6999) < 1.0);
        assert_eq!(dz.trigger(0.7), 1.0);
        assert_eq!(dz.trigger(1.0), 1.0);
    }

    #[test]
    fn invalid_config_values_fall_back_per_setting() {
        let ini = "left_stick_inner_deadzone = 40
                   left_stick_outer_deadzone = 31
                   right_stick_inner_deadzone = -4
                   right_stick_outer_deadzone = 30
                   left_trigger_inner_deadzone = NaN
                   left_trigger_outer_deadzone = 2.5
                   right_trigger_inner_deadzone = 99999";
        assert_eq!(parse(ini), [40, 0, 0, 30, 0, 0, 0, 0]);
        assert_eq!(parse(""), [0; 8]);
    }

    #[test]
    fn calibration_persists_and_resets_without_touching_other_settings() {
        let root = std::env::temp_dir().join(format!(
            "vodka-calibration-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let config = root.join("controller-calibration.ini");
        let other = root.join("settings.ini");
        std::fs::write(&other, "existing game settings").unwrap();
        let p = Preferences::open(Some(config.clone()));
        p.adjust(0, 100).unwrap();
        p.adjust(0, -1).unwrap();
        p.adjust(3, 10).unwrap();
        p.adjust(6, -1).unwrap();
        assert_eq!(p.values(), [39, 0, 0, 10, 0, 0, 0, 0]);
        let reopened = Preferences::open(Some(config.clone()));
        assert_eq!(reopened.values(), p.values());
        reopened.change(|values| *values = Values::default()).unwrap();
        assert_eq!(Preferences::open(Some(config)).values(), [0; 8]);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "existing game settings");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_calibration_write_does_not_change_live_values() {
        let p = Preferences::open(None);
        assert!(p.adjust(0, 1).is_err());
        assert_eq!(p.values(), Values::default());
    }

    #[test]
    fn calibration_forwards_host_identity_and_rumble() {
        use super::super::{Feedback, Hub, KeyState, Motors, Rumbler, Source};

        struct Host(std::sync::Arc<Mutex<Option<(usize, Motors)>>>);
        impl Source for Host {
            fn pad(&mut self, slot: usize) -> Option<(PadState, u32)> {
                (slot == 2).then_some((PadState { buttons: 7, ..PadState::default() }, 2))
            }
            fn pad_is_playstation(&self, slot: usize) -> bool { slot == 2 }
            fn keys(&mut self) -> Vec<KeyState> { Vec::new() }
            fn rumbler(&self) -> Rumbler {
                let output = self.0.clone();
                Box::new(move |slot, request| *lock(&output) = Some((slot, request)))
            }
        }
        let output = std::sync::Arc::new(Mutex::new(None));
        let hub = Hub::new(Box::new(Host(output.clone())));
        let mut source = lock(&hub.source);
        assert!(source.pad(0).is_none());
        assert_eq!(correct(source.pad(2).unwrap().0, [12; 8]).buttons, 7);
        assert!(source.pad_is_playstation(2));
        assert!(!source.pad_is_playstation(0));
        let request = Feedback::default().motors(128, 4096);
        lock(&hub.rumbler)(2, request);
        assert_eq!(*lock(&output), Some((2, request)));
    }
}
