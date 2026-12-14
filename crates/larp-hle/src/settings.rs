//! The layer's settings for the title (`larp_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`larp_game::settings::When::Reset`).
//!
//! The same way, once the world draws, the HDR black level is given one
//! step off for a frame and then back, so the title's HDR picture takes its
//! HDR settings at a start where it would not (`hdr_step`).
//!
//! An option the title takes only at its start (the output size) is given
//! at the launch by its environment variable and is in neither the file nor
//! the menu (`larp_game::settings::Setting::at_launch`).

mod file;
mod menu;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_game::hooks::SettingsManager;
use larp_game::settings::{BLOCK_SIZE, Kind, SETTINGS, ScreenEffect, Setting, Target, When, size, size_of};

pub(crate) use menu::{BACK_PADS, BackPads, PAD_BACK, SCRIPT_BACK, input_with_pad_ids};
pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, TOGGLE, UP, input,
    input_with_keys,
};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
    /// The number the last apply put into the title's block for it (a field
    /// of the block whose value is ours): what [`applying`] tells a change
    /// made in the title's menu from ours by ([`adopt_title_changes`]).
    put: Option<f64>,
    /// The number the field had in the block the last apply made current.
    current: Option<f64>,
    /// What the title's settings menu's two copies of the block hold for
    /// the field, as far as the layer knows: read from the copy the menu
    /// made at its last open ([`title_menu_opened`]), then the value the
    /// native menu wrote into both copies at its update and acknowledged
    /// ([`keep_copies_in_step`]); `syncing` is a value being written there
    /// now (taken, not yet acknowledged). A block the menu's close carries
    /// back with one of these is no change of the player's ([`applying`]).
    copies: Option<f64>,
    syncing: Option<f64>,
    /// A change of ours went to the manager's set and its next apply makes
    /// it current: the value is kept for the open menu's copies
    /// ([`keep_copies_in_step`]).
    sync: bool,
    /// The number ([`FILE_REVISION`]) of the change that gave `wanted` its
    /// value; 0 for the file's at the start.
    changed: u64,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        match self.def.when {
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale) && !larp_gpu::dlss::live() => {
                When::Start("none of DLSS, FSR and XeSS is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            None if self.def.target == Target::FirstPersonFov => "Game default".to_owned(),
            Some(i) if self.def.target == Target::FirstPersonFov => format!("{} deg", self.def.choices[i].text),
            Some(i) if matches!(self.def.target, Target::Upscaler) && self.def.choices[i].text == "off" => {
                "Game Default (TAAU)".to_owned()
            }
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
    /// Fields changes of ours made current that the open menu's copies do
    /// not hold yet, one per option ([`keep_copies_in_step`]), and the
    /// generation the next one gets.
    to_copies: Vec<Applied>,
    generation: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// Counts the changes of the file's values ([`revision`]).
static REVISION: AtomicU64 = AtomicU64::new(0);
/// A change the title's own settings menu makes to a field of ours is kept
/// ([`adopt_title_changes`]).
static ADOPT: AtomicBool = AtomicBool::new(false);

// Whole degrees, with zero reserved for the game's own camera. The camera
// reads this on its hot path, including during an uncommitted F10 preview.
static FIRST_PERSON_FOV: AtomicU8 = AtomicU8::new(0);

/// Horizontal first-person FOV at 16:9, or None to leave the game in control.
pub fn first_person_fov() -> Option<f32> {
    let degrees = FIRST_PERSON_FOV.load(Ordering::Relaxed);
    (degrees != 0).then_some(f32::from(degrees))
}
/// The title's settings manager update's condition was hooked: a change
/// made while the title runs takes effect at once, and [`asking`] runs
/// every frame (the LOD scale's hold rides on it).
static LIVE: AtomicBool = AtomicBool::new(false);
/// The world LOD scale the layer asked for, as f32 bits (`0` = nothing
/// asked): the title's LOD start-up stores 1.0 over it and a subsystem init
/// 0.0, and its per-frame consumer divides by it, so [`lod_scale_once`]
/// puts the asked value back (larpcity/larp#1937).
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
/// Where the title keeps that scale in the image (the table's global; `0`
/// until `apps/larp` `hooks.rs` `lod_scale` installed it).
static LOD_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
/// Corrections said so far, to the log's sixteen lines a run.
static LOD_SAID: AtomicU8 = AtomicU8::new(0);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(value))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

/// LARP_PANEL_SCALE accepts either a percentage (120 or 120%) or the
/// equivalent factor (1.2). A bare percentage is unique to this setting.
fn parse_panel_scale_env(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Ok(percent) = text.parse::<f64>()
        && (75.0..=200.0).contains(&percent)
    {
        return Some(percent / 100.0);
    }
    parse_scale_env(text, 0.75, 2.0)
}

fn parse_scale_env(text: &str, min: f64, max: f64) -> Option<f64> {
    let t = text.trim();
    let v = if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        t.parse::<f64>().ok()?
    };
    (v.is_finite() && (min..=max).contains(&v)).then_some(v)
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = std::env::var(var).ok()?;
    let value = match s.target {
        Target::UpscalerScale => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| (0.33..=1.0).contains(v)),
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        // One of the option's own values, by its text, or its number; off
        // also leaves the title's upscaler unhooked
        // (`larp_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" if s.target == Target::Upscaler => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        // DLSS sharpening filter: rcas (0) or cas (1).
        Target::Sharpener => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "rcas" => Some(0.0),
            "1" | "cas" => Some(1.0),
            _ => None,
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        Target::FrameWarp => larp_gpu::framewarp::Mode::parse(&text).map(|m| f64::from(m as u8)),
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`).
        Target::OutputSize { .. } => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::TextureDetail | Target::FirstPerson => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::RayReconstruction | Target::FrameGenerationUi | Target::ScreenEffect(_) | Target::Hdr => {
            match text.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "false" | "no" => Some(0.0),
                "1" | "on" | "true" | "yes" => Some(1.0),
                _ => None,
            }
        }
        Target::DisplayMode => match text.trim().to_ascii_lowercase().as_str() {
            "windowed" | "window" | "0" => Some(0.0),
            "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" | "1" => {
                Some(1.0)
            }
            _ => None,
        },
        Target::FirstPersonFov => None,
        Target::Monitor => match text.trim().to_ascii_lowercase().as_str() {
            "auto" | "0" => Some(0.0),
            t => t.parse::<u8>().ok().filter(|n| (1..=4).contains(n)).map(f64::from),
        },
        Target::DrawScale => parse_scale_env(&text, 0.20, 1.50),
        Target::CrowdDensity | Target::TrafficDensity => parse_scale_env(&text, 0.0, 1.50),
        Target::PanelScale => parse_panel_scale_env(&text),
        Target::HdrPaperWhite => larp_gpu::hdr::parse_paper_white(&text).map(f64::from),
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use larp_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::FrameWarp => larp_gpu::framewarp::set_mode(larp_gpu::framewarp::Mode::from_u8(
            value.unwrap_or(0.0) as u8,
        )),
        Target::FrameGeneration => {
            larp_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => larp_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => larp_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => larp_gpu::sharpen::ask(value.unwrap_or(0.2)),
        Target::Sharpener => larp_gpu::sharpen::ask_mode(value.unwrap_or(0.0) as u32),
        Target::RayReconstruction => larp_gpu::rr::ask(value.map(|v| v != 0.0)),
        Target::FrameGenerationUi => larp_gpu::dlssfg::ask_ui_apart(value == Some(1.0)),
        Target::FrameGenerator => larp_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => larp_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::FirstPersonFov => FIRST_PERSON_FOV.store(value.unwrap_or(0.0) as u8, Ordering::Relaxed),
        // Read once, at the first translation; the aim vignette by `apps/larp` through
        // [`screen_effect_kept`].
        Target::ScreenEffect(effect) => {
            let kept = value.is_none_or(|v| v >= 0.5);
            match effect {
                ScreenEffect::DepthOfField => larp_gpu::shader_cache::ask_depth_of_field(kept),
                ScreenEffect::Vignette => larp_gpu::shader_cache::ask_vignette(kept),
                ScreenEffect::DarkEdges => larp_gpu::shader_cache::ask_dark_edges(kept),
                ScreenEffect::HeatHaze => larp_gpu::shader_cache::ask_heat_haze(kept),
                ScreenEffect::AimVignette => {}
            }
        }
        // Borderless fullscreen by default unless windowed is chosen.
        Target::DisplayMode => larp_gpu::ask_display_mode(value.is_none_or(|v| v >= 0.5)),
        Target::Monitor => larp_gpu::ask_monitor(value.map_or(0, |v| v as u8)),
        Target::Hdr => larp_gpu::hdr::ask_hdr(value.is_some_and(|v| v >= 0.5)),
        Target::HdrPaperWhite => larp_gpu::hdr::ask_paper_white(value.map(|v| v as f32)),
        Target::CrowdDensity => crate::population::set_crowd(value.map(|v| v as f32)),
        Target::TrafficDensity => crate::population::set_traffic(value.map(|v| v as f32)),
        Target::PanelScale => larp_gpu::overlay::ask_panel_scale((value.unwrap_or(1.0) * 100.0).round() as u32),
        Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => {}
    }
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => larp_gpu::reflex::status(),
        Target::FrameWarp => larp_gpu::framewarp::status(),
        Target::FrameGeneration => larp_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => larp_gpu::dlss::status(),
        Target::Sharpening | Target::Sharpener => larp_gpu::sharpen::status(),
        Target::RayReconstruction => larp_gpu::rr::status(),
        Target::FrameGenerator | Target::FrameGenerationUi => larp_gpu::dlssfg::status(),
        Target::TextureDetail => larp_gpu::cardmem::texture_drop_status(),
        Target::DisplayMode => larp_gpu::display_mode_status(),
        Target::Monitor => larp_gpu::monitor_status(),
        Target::Hdr | Target::HdrPaperWhite => larp_gpu::hdr::status(),
        Target::CrowdDensity => crate::population::crowd_status(),
        Target::TrafficDensity => crate::population::traffic_status(),
        Target::FirstPerson
        | Target::FirstPersonFov
        | Target::ScreenEffect(_)
        | Target::DrawScale
        | Target::PanelScale
        | Target::Field { .. }
        | Target::OutputSize { .. } => String::new(),
    }
}

fn read_settings(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.contains('\0') => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "settings.ini contains NUL bytes (expected UTF-8)",
        )),
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Flush a private sibling file, then check that the source has not changed
/// while writing. Never truncate a different writer's pending .ini.new file.
fn save(path: &Path, previous: Option<&str>, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let new = path.with_extension(format!("ini.{}.{id}.new", std::process::id()));
    let mut file = std::fs::File::create_new(&new)?;
    let result = (|| {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if read_settings(path)?.as_deref() != previous {
            return Err(std::io::Error::other("settings.ini changed while saving"));
        }
        std::fs::rename(&new, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(new);
    }
    result
}

/// A launcher edit or a temporary sharing violation at startup can make the
/// in-memory file stale. Apply only the F10 choice to the latest readable text.
fn save_choice(
    path: &Path,
    file: &mut file::File,
    def: &Setting,
    value: &str,
) -> std::io::Result<()> {
    let previous = read_settings(path)?;
    let mut pending = match &previous {
        Some(text) => file::File::parse(text),
        None => file::File::parse(&file.text()),
    };
    pending.set(def.key, value, def.page);
    save(path, previous.as_deref(), &pending.text())?;
    *file = pending;
    Ok(())
}

/// Numbers the changes of the file's values, taken under the settings' lock
/// ([`FileChoice`], [`Opt::changed`]).
static FILE_REVISION: AtomicU64 = AtomicU64::new(0);

/// One option's value for the file, as change `revision` of the file's
/// values: written the way F10 saves a choice ([`save_choice`]: onto the
/// file's latest text, nothing else changed). A change of the native menu
/// or of the title's menu is written after the settings' lock is let go, so
/// no thread that takes the lock (the title's apply, the native menu's rows)
/// waits for the disk; such writes can come from different threads in any
/// order ([`FileChoice::write`]).
struct FileChoice {
    path: PathBuf,
    def: &'static Setting,
    value: &'static str,
    revision: u64,
    /// The file's text to write onto where there is no file on the disk.
    fallback: String,
}

impl FileChoice {
    /// The next change: option `o` to `to`. Under the settings' lock.
    fn of(s: &State, o: usize, to: Pick) -> FileChoice {
        let def = s.opts[o].def;
        FileChoice {
            path: s.path.clone(),
            def,
            value: to.map_or("default", |i| def.choices[i].text),
            revision: FILE_REVISION.fetch_add(1, Ordering::AcqRel) + 1,
            fallback: s.file.text(),
        }
    }

    /// Writes it onto `file`'s text, which it then holds (F10's way, under
    /// the settings' lock), or onto `fallback` if `file` is `None`. Returns
    /// false, writing nothing, when a later change of the same option is in
    /// the file already: an older value never replaces a newer one. The one
    /// lock taken is the writer's own, never the settings' (which F10's
    /// change holds when it comes here).
    fn write(&self, file: Option<&mut file::File>) -> std::io::Result<bool> {
        static WRITTEN: Mutex<Vec<(PathBuf, &'static str, u64)>> = Mutex::new(Vec::new());
        let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
        let at = written.iter().position(|(path, key, _)| *path == self.path && *key == self.def.key);
        if at.is_some_and(|i| written[i].2 > self.revision) {
            return Ok(false);
        }
        let mut own;
        let file = match file {
            Some(file) => file,
            None => {
                own = file::File::parse(&self.fallback);
                &mut own
            }
        };
        // Where the file is gone, it is written again from the text last
        // written here, not from `file` or `fallback`: those can lack a
        // change of another option that was written after they were taken.
        static LAST: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let had = last.iter().position(|(path, _)| *path == self.path);
        if let Some(i) = had {
            if matches!(read_settings(&self.path), Ok(None)) {
                *file = file::File::parse(&last[i].1);
            }
        }
        save_choice(&self.path, file, self.def, self.value)?;
        match had {
            Some(i) => last[i].1 = file.text(),
            None => last.push((self.path.clone(), file.text())),
        }
        match at {
            Some(i) => written[i].2 = self.revision,
            None => written.push((self.path.clone(), self.def.key, self.revision)),
        }
        Ok(true)
    }
}

/// Offline translation needs the same screen effects as gameplay before
/// the first cache lookup. Do not create settings, initialize the F10 menu,
/// or apply unrelated options when preparing shaders.
pub fn prepare_screen_effects(path: &Path) {
    let text = read_settings(path).unwrap_or_else(|e| {
        tracing::warn!(error = ?e.kind(), "settings: could not read the screen effects for shader preparation, using defaults");
        None
    });
    let file = file::File::parse(text.as_deref().unwrap_or_default());
    for o in options(path, &file) {
        if matches!(o.def.target, Target::ScreenEffect(_)) {
            ours(o.def.target, o.written());
        }
    }
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
pub fn load(path: PathBuf) {
    let text = match read_settings(&path) {
        Ok(Some(text)) => text,
        Ok(None) => {
            let text = file::default_text();
            match save(&path, None, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let opts = options(&path, &file);
    for o in &opts {
        ours(o.def.target, o.written());
        if o.def.key == "frame_rate" {
            larp_gpu::frame::configure_fps(o.written().map(|v| v.round() as u32));
        }
    }
    install(path, file, opts);
}

/// The last valid file choice wins, with environment overrides taking
/// precedence through `Opt::written` on both startup paths.
fn options(path: &Path, file: &file::File) -> Vec<Opt> {
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
            put: None,
            current: None,
            copies: None,
            syncing: None,
            sync: false,
            changed: 0,
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        if o.def.at_launch() {
            // Not read from the file; `default` there asks for nothing.
            if !e.value.eq_ignore_ascii_case("default") {
                tracing::warn!(
                    "settings: {} line {}: {} is given at the launch ({}), not in this file; ignored",
                    path.display(),
                    e.line,
                    e.key,
                    o.def.env.unwrap_or_default()
                );
            }
            continue;
        }
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for o in &mut opts {
        o.running = o.wanted;
    }
    opts
}

fn install(path: PathBuf, file: file::File, opts: Vec<Opt>) {
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.iter().filter(|o| !o.def.at_launch()).count(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match &o.env {
            Some((_, v)) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            None => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
        to_copies: Vec::new(),
        generation: 0,
    });
}

/// The output size this run asks for (the environment's); `None` where the
/// title keeps its own saved one. Known from [`load`] on.
pub fn output_size() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    let o = s.opts.iter().find(|o| matches!(o.def.target, Target::OutputSize { .. }))?;
    o.env.as_ref().map(|(_, v)| size_of(*v))
}

/// Whether this run keeps one of the title's screen effects (the variable's value, else the
/// file's at the start; kept at default and before the settings are loaded): for
/// `apps/larp`'s patch before the title runs.
pub fn screen_effect_kept(effect: ScreenEffect) -> bool {
    let guard = state();
    let Some(s) = guard.as_ref() else { return true };
    s.opts
        .iter()
        .find(|o| o.def.target == Target::ScreenEffect(effect))
        .and_then(Opt::written)
        .is_none_or(|v| v >= 0.5)
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start. `by` names
/// who asked, for the log (`menu` for F10). F10's way: the file is written
/// before this returns, under the caller's lock, and nothing changes unless
/// it was ([`set`] writes it after the lock is let go).
fn change(s: &mut State, o: usize, to: Pick, by: &str) {
    let opt = &s.opts[o];
    if opt.wanted == to {
        return;
    }
    let def = opt.def;
    let choice = FileChoice::of(s, o, to);
    // Under the lock no later change of the option can be numbered, so it is
    // written or it failed.
    if let Err(e) = choice.write(Some(&mut s.file)) {
        // The FOV slider previews before confirmation. All other choices
        // remain unapplied until the save succeeds, so retry stays possible.
        if def.target == Target::FirstPersonFov {
            ours(def.target, s.opts[o].written());
        }
        s.menu.note = Some("Could not save settings.ini. Check file access and try again.".into());
        tracing::warn!(path = %s.path.display(), %e, "settings: menu choice not saved");
        return;
    }
    let line = changed(s, o, to, by, choice.revision);
    println!("{line}; written to {}", s.path.display());
}

/// Option `o`'s value `to`, written to the file as change `revision`, is
/// the file's value now: given to the title at once or at the next start.
/// The log line, but for where it was written.
fn changed(s: &mut State, o: usize, to: Pick, by: &str, revision: u64) -> String {
    let opt = &mut s.opts[o];
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    opt.changed = revision;
    REVISION.fetch_add(1, Ordering::Release);
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    format!("settings       {by}: {} {} -> {}, {when}", def.key, was, opt.text(to))
}

/// An option as the menus list it, and how it stands in this run
/// ([`listed`], [`option`]).
#[derive(Debug, Clone)]
pub struct Listing {
    pub def: &'static Setting,
    /// When a change takes effect in this run (the table's, unless a hook
    /// this needs is missing).
    pub when: When,
    /// The variable that fixes it in this run: a change is refused.
    pub fixed_by: Option<&'static str>,
    /// The file's value: one of `def.choices`, or `None`, `default`.
    pub wanted: Pick,
    /// The number that value stands for: the choice's, or for `default` the
    /// layer's own default or the title's value as its first apply showed
    /// it; `None` where neither is known (yet). The environment's while it
    /// fixes the option.
    pub value: Option<f64>,
    /// The menu's text of the file's value, of `default` and of each choice.
    pub text: String,
    pub default_text: String,
    pub choices: Vec<String>,
    /// The choices the menus leave out in this run (they cannot be set).
    pub hidden: Vec<usize>,
}

/// Why [`set`] did not change an option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetError {
    /// The settings are not loaded ([`load`]).
    NotLoaded,
    /// No option has this key.
    Unknown,
    /// The option is in neither the file nor the menus (given at the launch
    /// alone, or kept in the file only).
    NotListed,
    /// A variable fixes it in this run.
    Fixed(&'static str),
    /// Not one of its choices, or one the menus leave out in this run.
    NoChoice,
    /// The file could not be written (the log says why): nothing changed,
    /// as with F10.
    NotWritten,
    /// A later change of the option (F10's, the title's menu's) came first
    /// and stands.
    Replaced,
}

fn listed_opt(o: &Opt) -> bool {
    !o.def.at_launch() && !o.def.ini_only()
}

fn listing(o: &Opt, live: bool) -> Listing {
    let value = match &o.env {
        Some((_, v)) => Some(*v),
        None => match o.wanted {
            Some(i) => Some(o.def.choices[i].value),
            None => match o.def.target.layer_default() {
                Some(text) => parse(o.def, text).flatten().map(|i| o.def.choices[i].value),
                None => o.title,
            },
        },
    };
    Listing {
        def: o.def,
        when: o.when(live),
        fixed_by: o.env.as_ref().and(o.def.env),
        wanted: o.wanted,
        value,
        text: o.text(o.wanted),
        default_text: o.text(None),
        choices: (0..o.def.choices.len()).map(|i| o.text(Some(i))).collect(),
        hidden: (0..o.def.choices.len()).filter(|&i| menu::hidden(o.def, i + 1)).collect(),
    }
}

/// The options the menus list, in their order (the table's), as they stand
/// now; empty before [`load`].
pub fn listed() -> Vec<Listing> {
    let guard = state();
    let Some(s) = guard.as_ref() else { return Vec::new() };
    s.opts.iter().filter(|o| listed_opt(o)).map(|o| listing(o, s.live)).collect()
}

/// One option the menus list, by its key.
pub fn option(key: &str) -> Option<Listing> {
    let guard = state();
    let s = guard.as_ref()?;
    s.opts
        .iter()
        .find(|o| o.def.key == key && listed_opt(o))
        .map(|o| listing(o, s.live))
}

/// Sets the file's value of option `key` to `to` (`None`: `default`) by the
/// way the F10 menu changes it: checked as the menu checks it, written to
/// the file (as F10 writes a choice), and given to the title at once or at
/// the next start, which is returned. `by` names who asked, for the log
/// line. Unlike F10's change the file is written with the settings' lock
/// let go; as with F10's, nothing changes unless it was written.
pub fn set(key: &str, to: Pick, by: &str) -> Result<When, SetError> {
    let choice = {
        let mut guard = state();
        let s = guard.as_mut().ok_or(SetError::NotLoaded)?;
        let o = s.opts.iter().position(|o| o.def.key == key).ok_or(SetError::Unknown)?;
        let opt = &s.opts[o];
        if !listed_opt(opt) {
            return Err(SetError::NotListed);
        }
        if let (Some(_), Some(var)) = (&opt.env, opt.def.env) {
            return Err(SetError::Fixed(var));
        }
        if to.is_some_and(|i| i >= opt.def.choices.len() || menu::hidden(opt.def, i + 1)) {
            return Err(SetError::NoChoice);
        }
        if opt.wanted == to {
            return Ok(opt.when(s.live));
        }
        FileChoice::of(s, o, to)
    };
    match choice.write(None) {
        Ok(true) => {}
        Ok(false) => return Err(SetError::Replaced),
        Err(e) => {
            tracing::warn!(path = %choice.path.display(), %e, "settings: {by}: {key} not saved");
            return Err(SetError::NotWritten);
        }
    }
    let mut guard = state();
    let s = guard.as_mut().ok_or(SetError::NotLoaded)?;
    let o = s
        .opts
        .iter()
        .position(|o| o.def.key == key)
        .filter(|_| s.path == choice.path)
        .ok_or(SetError::NotLoaded)?;
    // A later change of the option was made meanwhile (and written in its
    // order): it stands.
    if s.opts[o].changed > choice.revision {
        return Err(SetError::Replaced);
    }
    s.file.set(choice.def.key, choice.value, choice.def.page);
    let when = s.opts[o].when(s.live);
    let line = changed(s, o, to, by, choice.revision);
    drop(guard);
    println!("{line}; written to {}", choice.path.display());
    Ok(when)
}

/// A number that moves at every change of a value of the file, from any
/// menu or the title's own ([`set`]): a menu showing the values reads them
/// again when it moves.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// From now on a change the title's own settings menu commits to a field
/// of the block whose value comes from the file is the file's new value
/// ([`applying`]), where it would otherwise be put back at the same apply.
/// Asked by `larp-nativemenu`, which also says when the title's menu opens
/// ([`title_menu_opened`]).
pub fn adopt_title_changes() {
    ADOPT.store(true, Ordering::Release);
}

/// The title's settings menu opened; `copy` is the copy of the block it
/// made at its open (the one it puts back when the player discards the
/// menu's changes; its working copy is made from it). What the menu's copies
/// hold is taken from it, field by field ([`Opt::copies`]), so a field they
/// carry back unchanged at the menu's close is taken neither for the
/// player's change ([`title_changed`]) nor, for an option at `default`, for
/// the title's own value ([`carried_back`]). The values the copies are to
/// get ([`keep_copies_in_step`]) start again from what the copy lacks: a
/// field the current block holds otherwise was made current by an apply
/// after the menu made its copy (an apply runs on its own thread), so it is
/// kept for the copies, under the same lock as the copy's values, and not
/// lost. `None` when the copy cannot be read: the copies are then taken to
/// hold the current block.
pub fn title_menu_opened(copy: Option<&[u8]>) {
    let copy = copy.filter(|c| c.len() >= BLOCK_SIZE);
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    s.to_copies.clear();
    let keep = ADOPT.load(Ordering::Acquire);
    for o in &mut s.opts {
        o.syncing = None;
        let Target::Field { at, kind } = o.def.target else {
            o.copies = None;
            continue;
        };
        // SAFETY: a whole block (checked above), the field inside it (the table).
        o.copies = match copy {
            Some(c) => Some(unsafe { read(c.as_ptr(), at, kind) }),
            None => o.current,
        };
        if let (true, Some(now), Some(held)) = (keep, o.current, o.copies)
            && (now - held).abs() > 1e-4
        {
            s.generation += 1;
            s.to_copies.push(Applied::of(o.def.key, at, kind, now, o.number(now), s.generation));
        }
    }
    APPLIED_WAITING.store(!s.to_copies.is_empty(), Ordering::Release);
}

/// A field of the title's settings block that a change of ours made
/// current: where it lies in a block and its bytes there.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub key: &'static str,
    /// The offset in a block and the field's bytes (`len` of `bytes`).
    pub at: usize,
    bytes: [u8; 4],
    len: usize,
    /// The number the bytes stand for, and as the menus word it, for the log.
    value: f64,
    pub text: String,
    /// Which change of the option it is (a later one replaces it).
    generation: u64,
}

impl Applied {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// The field `at` of kind `kind` holding `v`, as [`write`] puts it.
    fn of(key: &'static str, at: usize, kind: Kind, v: f64, text: String, generation: u64) -> Applied {
        let mut field = [0u8; 4];
        // SAFETY: a buffer of four bytes, the field at its start.
        unsafe { write(field.as_mut_ptr(), 0, kind, v) };
        Applied {
            key,
            at,
            bytes: field,
            len: match kind {
                Kind::Bool => 1,
                Kind::U32 | Kind::I32 | Kind::F32 => 4,
            },
            value: v,
            text,
            generation,
        }
    }
}

/// `State::to_copies` has entries: the one thing a menu update reads while
/// none waits.
static APPLIED_WAITING: AtomicBool = AtomicBool::new(false);

/// Keeps `a` for the menu's copies, replacing an earlier value of the same
/// option.
fn keep_applied(s: &mut State, mut a: Applied) {
    s.generation += 1;
    a.generation = s.generation;
    s.to_copies.retain(|b| b.key != a.key);
    s.to_copies.push(a);
    APPLIED_WAITING.store(true, Ordering::Release);
}

/// The fields changes of ours made current that the open menu's copies do
/// not hold yet, one per option (the latest): taken to be written there,
/// each option's value `syncing` until [`acknowledge`] says it was.
fn take_applied() -> Vec<Applied> {
    if !APPLIED_WAITING.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return Vec::new() };
    let taken = std::mem::take(&mut s.to_copies);
    APPLIED_WAITING.store(false, Ordering::Release);
    for a in &taken {
        if let Some(o) = s.opts.iter_mut().find(|o| o.def.key == a.key) {
            o.syncing = Some(a.value);
        }
    }
    taken
}

/// The values `taken` are in the menu's copies now.
fn acknowledge(taken: &[Applied]) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    for a in taken {
        if let Some(o) = s.opts.iter_mut().find(|o| o.def.key == a.key) {
            o.copies = Some(a.value);
            o.syncing = None;
        }
    }
}

/// Writes one field of a settings block at its own width (a byte, or four
/// bytes as one store where they are aligned for it), so a thread of the
/// title reading the field meanwhile sees the old value or the new one.
///
/// # Safety
/// `at` is a writable field of `bytes.len()` (1 or 4) bytes.
unsafe fn store_field(at: *mut u8, bytes: &[u8]) {
    use std::sync::atomic::{AtomicU8, AtomicU32};
    // SAFETY: by the caller; the atomics need only their alignment, checked.
    unsafe {
        if bytes.len() == 4 && at.align_offset(4) == 0 {
            let v = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            AtomicU32::from_ptr(at.cast::<u32>()).store(v, Ordering::Relaxed);
        } else {
            for (i, &b) in bytes.iter().enumerate() {
                AtomicU8::from_ptr(at.add(i)).store(b, Ordering::Relaxed);
            }
        }
    }
}

/// Whether [`keep_copies_in_step`] has anything to write (a load, no lock:
/// for a caller that checks the copies before it asks).
pub fn copies_waiting() -> bool {
    APPLIED_WAITING.load(Ordering::Acquire)
}

/// While the title's settings menu is open, at its update: the values
/// changes of ours made current since it opened (on the native rows, in
/// F10, F7) into each of `copies`, the menu's copies of the block (its
/// working copy, which its close compares with the current block and
/// commits, and the copy its discard puts back), so neither carries an
/// older value of ours back at the close and a change of ours alone leaves
/// no difference for the close to find. Each is written first and then
/// acknowledged, so [`applying`] knows what the copies hold. Empty unless
/// [`adopt_title_changes`] was asked. Returns what was written, for the log.
///
/// # Safety
/// Each of `copies` is a writable settings block of [`BLOCK_SIZE`] bytes.
pub unsafe fn keep_copies_in_step(copies: &[*mut u8]) -> Vec<Applied> {
    let taken = take_applied();
    if taken.is_empty() {
        return taken;
    }
    for a in taken.iter().filter(|a| a.at + a.len <= BLOCK_SIZE) {
        for &copy in copies {
            // SAFETY: a field inside the block (checked), by the caller.
            unsafe { store_field(copy.add(a.at), a.bytes()) };
        }
    }
    acknowledge(&taken);
    taken
}

/// The field `target` of `block` as an [`Applied`] for option `o`; `None`
/// for one of the layer's own options and the output size.
///
/// # Safety
/// As [`read`].
unsafe fn applied(block: *const u8, o: &Opt) -> Option<Applied> {
    let Target::Field { at, kind } = o.def.target else {
        return None;
    };
    // SAFETY: inside the block (the table), by the caller.
    let v = unsafe { read(block, at, kind) };
    Some(Applied::of(o.def.key, at, kind, v, o.number(v), 0))
}

/// Whether `v` is a value the title's menu's copies hold for option `o`, or
/// one being written into them now.
fn in_copies(o: &Opt, v: f64) -> bool {
    let same = |c: f64| (c - v).abs() <= 1e-4;
    o.copies.is_some_and(same) || o.syncing.is_some_and(same)
}

/// Whether `was`, the value a block the title applies holds for option `o`
/// whose value `v` is ours (from the file), is a change of the title's menu:
/// neither ours now, nor the one the last apply put in, nor one the menu's
/// copies hold (they carry it back unchanged at its close). Never for an
/// option a variable fixes, nor before ours were put in once.
fn title_changed(o: &Opt, was: f64, v: f64) -> bool {
    let differs = |ours: f64| (ours - was).abs() > 1e-4;
    o.env.is_none()
        && matches!(o.def.target, Target::Field { .. })
        && differs(v)
        && o.put.is_some_and(differs)
        && !in_copies(o, was)
}

/// The title's own value of option `o`, at `default` (none of ours is
/// written), when `was`, the value a block the title applies holds for it,
/// is not it but one the title's menu's copies hold: the menu's close
/// carries that back (the player kept or discarded the menu's changes), and
/// it is a value of ours from before the option went to `default`, not the
/// title's own. `None` otherwise, and before the title's own value is known.
/// The player's own change of the field in the title's menu to exactly that
/// value reads the same and is put back too.
fn carried_back(o: &Opt, was: f64) -> Option<f64> {
    let own = o.title?;
    (in_copies(o, was) && (own - was).abs() > 1e-4).then_some(own)
}

/// Changes waiting for [`save_now`]: taken under the settings' lock, written
/// off it.
static TO_SAVE: Mutex<Vec<FileChoice>> = Mutex::new(Vec::new());

/// Writes `choices` from a thread of its own, soon: for a change seen on a
/// title thread, which is not held by the disk. Under the settings' lock
/// (it numbers them); only [`TO_SAVE`]'s short lock is taken here.
fn save_soon(choices: Vec<FileChoice>) {
    TO_SAVE.lock().unwrap_or_else(|e| e.into_inner()).extend(choices);
    static SAVER: std::sync::OnceLock<std::sync::mpsc::Sender<()>> = std::sync::OnceLock::new();
    let tx = SAVER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("settings: save".into()).spawn(move || {
            while rx.recv().is_ok() {
                while rx.try_recv().is_ok() {}
                save_now();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("settings: no thread to write the file ({e}); a change of the title's menu is kept for this run only");
        }
        tx
    });
    let _ = tx.send(());
}

/// Writes the changes [`save_soon`] was given, with the settings' lock let
/// go. One caller at a time (the save thread, a test), so a caller that
/// returns has seen every change given before it was called written.
fn save_now() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let taken = std::mem::take(&mut *TO_SAVE.lock().unwrap_or_else(|e| e.into_inner()));
    for choice in taken {
        if let Err(e) = choice.write(None) {
            tracing::warn!(
                "settings: {} = {} not written to {} ({e}); kept for this run only",
                choice.def.key,
                choice.value,
                choice.path.display()
            );
        }
    }
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    LIVE.store(live, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        larp_gpu::on_report(count::report);
    }
}

/// Whether the title's update's condition is hooked: a change made while
/// the title runs takes effect at once, and [`asking`] (with the LOD
/// scale's hold in it) runs every frame.
pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

/// Where the title keeps its world LOD scale, in the image
/// (`larp_game::hooks::LodScale`).
pub fn lod_scale_at(at: usize) {
    LOD_SCALE_AT.store(at, Ordering::Relaxed);
}

/// The world LOD scale this run holds, `None` for the title's own.
fn lod_want(want: Option<f64>) {
    LOD_WANT.store(want.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

/// What the `lod_scale` field of `block` asks the world LOD scale to be,
/// when the layer put it there (the option itself, or `draw_scale` scaling
/// the title's own value); `None` leaves the title's own value alone.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn lod_asked(block: *const u8, opts: &[Opt], draw_scaled: bool) -> Option<f64> {
    let o = opts.iter().find(|o| o.def.key == "lod_scale")?;
    if o.written().is_none() && !draw_scaled {
        return None;
    }
    // SAFETY: the caller's block.
    unsafe { get(block, o.def.target) }.filter(|v| *v > 0.0)
}

/// One look at the title's world LOD scale and its correction: the value
/// found before the write, when it wrote. Nothing is touched while nothing
/// is asked for, and an equal value is not written again.
fn lod_hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    // SAFETY: the global the table names, in the image at `at` (the caller
    // stored the table's RVA plus the base, before the title ran): a f32,
    // read and written here as the u32 the title's own store makes it.
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    // SAFETY: as above; the same width and alignment the title stores it
    // with.
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

/// Whether a correction may be said: sixteen lines a run, then silence.
fn lod_say(said: &AtomicU8) -> bool {
    let n = said.load(Ordering::Relaxed);
    if n >= 16 {
        return false;
    }
    said.store(n + 1, Ordering::Relaxed);
    true
}

/// One hold of the title's world LOD scale: what the layer asked for is put
/// back whenever the title has replaced it (its LOD start-up stores 1.0 at
/// +0x1df504d, a subsystem init 0.0 at +0x5c7c855, and the per-frame
/// consumer divides by it, so 0.0 is worse than 1.0).
///
/// Called at the entry of the settings manager update's condition, which
/// the title asks every frame in the world, so the correction lands before
/// the next frame; from a thread's loop when that condition is not watched.
pub fn lod_scale_once() {
    let want = LOD_WANT.load(Ordering::Relaxed);
    let Some(was) = lod_hold(want, LOD_SCALE_AT.load(Ordering::Relaxed)) else {
        return;
    };
    if lod_say(&LOD_SAID) {
        tracing::info!(
            "settings: object detail distance put back to {} (the title's LOD start-up stored {})",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::FrameWarp
            | Target::Upscaler
            | Target::Sharpening
            | Target::Sharpener
            | Target::RayReconstruction
            | Target::FrameGenerationUi
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::FirstPersonFov
            | Target::ScreenEffect(_)
            | Target::DisplayMode
            | Target::Monitor
            | Target::Hdr
            | Target::HdrPaperWhite
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::PanelScale => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::FrameWarp
            | Target::Upscaler
            | Target::Sharpening
            | Target::Sharpener
            | Target::RayReconstruction
            | Target::FrameGenerationUi
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::FirstPersonFov
            | Target::ScreenEffect(_)
            | Target::DisplayMode
            | Target::Monitor
            | Target::Hdr
            | Target::HdrPaperWhite
            | Target::DrawScale
            | Target::CrowdDensity
            | Target::TrafficDensity
            | Target::PanelScale => {}
        }
    }
}

fn is_draw_scale_controlled(key: &str) -> bool {
    matches!(key, "lod_scale" | "grass_lod" | "small_cull_threshold")
}

fn draw_scale_value(opts: &[Opt]) -> Option<f64> {
    opts.iter()
        .find(|o| o.def.target == Target::DrawScale)
        .and_then(Opt::written)
}

/// Scales un-overridden draw-distance fields (`lod_scale`, `grass_lod`,
/// and inverse `small_cull_threshold` for `< 1.0`) from their captured base `o.title`,
/// or restores `o.title` when `scale` is `None`.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_draw_scale(block: *mut u8, opts: &[Opt], scale: Option<f64>) {
    for o in opts {
        if !is_draw_scale_controlled(o.def.key) || o.written().is_some() {
            continue;
        }
        let Some(base) = o.title else {
            continue;
        };
        let val = match scale {
            None => base,
            Some(s) => match o.def.key {
                "lod_scale" => {
                    if base > 0.0 {
                        (base * s).clamp(0.15, 4.0)
                    } else {
                        base
                    }
                }
                "grass_lod" => {
                    if base > 0.0 {
                        (base * s).clamp(0.10, 4.0)
                    } else {
                        base
                    }
                }
                "small_cull_threshold" => {
                    if s < 1.0 {
                        if base > 0.0 {
                            (base / s).min(4.0)
                        } else {
                            ((1.0 - s) * 2.5).clamp(0.0, 4.0)
                        }
                    } else {
                        base
                    }
                }
                _ => base,
            },
        };
        // SAFETY: `o.def.target` is a valid `Target::Field` within `BLOCK_SIZE` bytes of `block`.
        unsafe { put(block, o.def.target, val) };
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    // Vibration & Haptics Strength, confirmed at all 11 positions in
    // 1.0.2.1. The title copies this u32 at +0x1d708fe. Observe it even
    // when no launcher settings override is active.
    // SAFETY: block is BLOCK_SIZE bytes and contains this field at +0x230.
    let strength = unsafe { block.add(0x230).cast::<u32>().read_unaligned() };
    crate::modules::gameinput::set_feedback_strength(strength);
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let draw_scale = draw_scale_value(&s.opts);
    let adopt = ADOPT.load(Ordering::Acquire) && !first;
    // The apply of the HDR black level's one-frame step ([`hdr_step`]): the
    // stepped level is ours, not a change made in the title's menu.
    let stepping = HDR_STEP.load(Ordering::Acquire) == STEP_GIVEN;
    let mut ours = Vec::new();
    let mut adopted = Vec::new();
    let mut put_back = Vec::new();
    for o in &mut s.opts {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        match o.written() {
            None => {
                o.put = None;
                // The draw scale writes the scaled fields itself below.
                let scaled = draw_scale.is_some() && is_draw_scale_controlled(o.def.key);
                if let Some(own) = (adopt && !scaled).then(|| carried_back(o, was)).flatten() {
                    // SAFETY: the caller's block, writable.
                    unsafe { put(block, o.def.target, own) };
                    put_back.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(was),
                        o.number(own)
                    ));
                    continue;
                }
                if first
                    || o.title.is_none()
                    || !(draw_scale.is_some() && is_draw_scale_controlled(o.def.key))
                {
                    o.title = Some(was);
                }
            }
            // The player changed it in the title's menu: the new value is the
            // file's, as if chosen in F10 (`default` when no choice has it);
            // the block keeps it.
            Some(v)
                if adopt
                    && !(stepping && o.def.key == "hdr_black_level")
                    && title_changed(o, was, v) =>
            {
                let pick = o.def.choices.iter().position(|c| (c.value - was).abs() < 1e-4);
                let before = o.text(o.wanted);
                o.wanted = pick;
                o.running = pick;
                o.queued = None;
                o.title = Some(was);
                o.put = pick.map(|i| o.def.choices[i].value);
                adopted.push((o.def, before, o.text(pick), pick));
            }
            Some(v) => {
                o.put = Some(v);
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("LARP_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LARP_FRAME_RATE)"
                    );
                }
            }
        }
    }
    let mut to_save = Vec::new();
    for (def, before, now, pick) in &adopted {
        let Some(o) = s.opts.iter().position(|o| o.def.key == def.key) else { continue };
        let choice = FileChoice::of(s, o, *pick);
        s.opts[o].changed = choice.revision;
        s.file.set(def.key, choice.value, def.page);
        REVISION.fetch_add(1, Ordering::Release);
        println!(
            "settings       the title's menu: {} {before} -> {now}, kept; written to {}",
            def.key,
            s.path.display()
        );
        to_save.push(choice);
    }
    if !to_save.is_empty() {
        save_soon(to_save);
    }
    if !put_back.is_empty() {
        println!(
            "settings       the title's menu gave back values of ours its options no longer have: {}; the title's own put back",
            put_back.join(", ")
        );
    }
    if let Some(scale) = draw_scale {
        // SAFETY: `block` is writable (`BLOCK_SIZE` bytes) per caller contract.
        unsafe { apply_draw_scale(block, &s.opts, Some(scale)) };
        if first {
            ours.push(format!("draw_scale {}%", (scale * 100.0).round() as u32));
        }
        // The scaled fields are ours too while the draw scale is set
        // ([`title_changed`]).
        for o in s
            .opts
            .iter_mut()
            .filter(|o| is_draw_scale_controlled(o.def.key) && o.written().is_none())
        {
            if o.title.is_some() {
                // SAFETY: the caller's block.
                o.put = unsafe { get(block, o.def.target) };
            }
        }
    }
    // The world LOD scale's hold (larpcity/larp#1937): what this block asks.
    // SAFETY: the caller's block.
    lod_want(unsafe { lod_asked(block, &s.opts, draw_scale.is_some()) });
    // SAFETY: the caller's block, writable.
    unsafe { ui_layout(block, first) };
    let mut keep = Vec::new();
    for o in &mut s.opts {
        if !matches!(o.def.target, Target::Field { .. }) {
            continue;
        }
        // SAFETY: the caller's block.
        o.current = unsafe { get(block, o.def.target) };
        if std::mem::take(&mut o.sync) {
            // SAFETY: as above.
            keep.extend(unsafe { applied(block, o) });
        }
    }
    for a in keep {
        keep_applied(s, a);
    }
    if HDR_STEP.load(Ordering::Acquire) == STEP_GIVEN {
        // The apply of the step: our own black level, if set, would undo it.
        if let Some(at) = black_level_at() {
            let to = stepped(STEP_FROM.load(Ordering::Relaxed));
            // SAFETY: the caller's block, writable; a field of the table.
            unsafe { write(block, at, Kind::U32, f64::from(to)) };
        }
        HDR_STEP.store(STEP_BACK, Ordering::Release);
    }
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// The output this run's first settings apply made current.
struct RunOutput {
    /// The size the title makes its targets at, once (`(0, 0)` before it).
    size: (u32, u32),
    /// Whether that is the listed size put in place of one the title does
    /// not list ([`settle_output`]): kept so at every apply.
    fell_back: bool,
}

static RUN_OUTPUT: std::sync::Mutex<RunOutput> = std::sync::Mutex::new(RunOutput {
    size: (0, 0),
    fell_back: false,
});

/// The run's output size in `block` (its width and height at `at`): read at
/// the first apply into `run`. A size the title does not list (16:10: asked
/// for, or saved from a run that had `larp-ultrawide`'s any-resolution
/// patches) without such patches in (`patched`, asked then: none asked
/// for, or they declined) would leave the title on one of its own modes
/// while the budget was sized for this one, so the listed size inside it
/// takes its place; the budget follows (`ON_OUTPUT`). That stays so at every
/// later apply, which would otherwise put the environment's size back
/// (`applying`) for the next frame reset to build its targets at.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn settle_output(
    block: *mut u8,
    (width_at, height_at): (usize, usize),
    first: bool,
    run: &mut RunOutput,
    patched: impl FnOnce() -> bool,
) {
    // SAFETY: inside the block (the table), by the caller.
    unsafe {
        if first {
            run.size = (
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            );
            let (w, h) = run.size;
            if w != 0 && h != 0 && !larp_game::settings::title_lists(w, h) && !patched() {
                let (lw, lh) = listed_within(w, h);
                println!(
                    "ui layout      output {w}x{h} is not one of the title's sizes and no any-resolution patches are in (see the uw: lines): {lw}x{lh}"
                );
                run.size = (lw, lh);
                run.fell_back = true;
            }
        }
        if run.fell_back {
            write(block, width_at, Kind::U32, f64::from(run.size.0));
            write(block, height_at, Kind::U32, f64::from(run.size.1));
        }
    }
}

/// Called once with the run's output size at the first settings apply,
/// before the title makes its back buffers ([`on_output`]).
static ON_OUTPUT: std::sync::OnceLock<Box<dyn Fn(u32, u32) + Send + Sync>> = std::sync::OnceLock::new();

/// `f` is called once with the run's output size, at the title's first
/// settings apply: the size whichever way it was chosen (the environment,
/// or the title's own saved one), for what must be sized from it
/// before the title makes its back buffers (`apps/larp` hooks'
/// `backbuffer_budget`).
pub fn on_output(f: impl Fn(u32, u32) + Send + Sync + 'static) {
    let _ = ON_OUTPUT.set(Box::new(f));
}

/// Whether `larp-ultrawide`'s any-resolution patches are in the title this
/// run (`apps/larp` mods, before the title starts, give the question;
/// [`ui_layout`] asks it once, at the first settings apply): only then does
/// the title take an output size it does not list.
static ANY_SIZE: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>> =
    std::sync::OnceLock::new();

/// Gives [`ANY_SIZE`]'s question: `patched` answers whether the
/// any-resolution patches are in, and from then on that they stay as they
/// are (`larp_ultrawide::settle`).
pub fn any_size_patches(patched: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = ANY_SIZE.set(Box::new(patched));
}

fn any_size() -> bool {
    ANY_SIZE.get().is_some_and(|patched| patched())
}

/// The largest of the title's own sizes inside `w` x `h` (the smallest of
/// them when none fits).
fn listed_within(w: u32, h: u32) -> (u32, u32) {
    larp_game::settings::TITLE_SIZES
        .iter()
        .copied()
        .filter(|&(lw, lh)| lw <= w && lh <= h)
        .max_by_key(|&(lw, lh)| u64::from(lw) * u64::from(lh))
        .unwrap_or((1280, 720))
}

/// Retail b99f876b: the UI plane (the video settings' `uiOverlay` +0x638 and
/// `uiResolution` +0x63C, +0x640). With it on, the title makes a second set
/// of back buffers at that size, draws its interface into it and hands both
/// planes over (`larp_gpu` planes stretches each over the window). With an
/// output other than 4K it is on at 4K, as the back-buffer budget sized for
/// that output expects (`apps/larp` hooks' `backbuffer_budget`), also for a
/// size the title does not list (16:10): `larp-ultrawide` reads this layer's
/// detour of the settings apply as a fork that forces 3840x2160 here, and
/// maps its UI from that size; at 4K it is
/// off, as the stock budget expects (a flag the title saved from a run at
/// another size would otherwise stay on). The size is the run's, from its
/// first apply: the title makes its back buffers once.
///
/// # Safety
/// `block` must be the title's settings block, writable.
unsafe fn ui_layout(block: *mut u8, first: bool) {
    let Some((width_at, height_at)) = SETTINGS.iter().find_map(|d| match d.target {
        Target::OutputSize { width_at, height_at } => Some((width_at, height_at)),
        _ => None,
    }) else {
        return;
    };
    let mut guard = RUN_OUTPUT.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: inside the block (the table), by the caller.
    unsafe {
        settle_output(block, (width_at, height_at), first, &mut guard, any_size);
        let run = &guard.size;
        if first {
            println!(
                "ui layout      output {}x{}; the title's UI plane as it came: on {}, {}x{}",
                run.0,
                run.1,
                read(block, 0x638, Kind::Bool),
                read(block, 0x63C, Kind::U32),
                read(block, 0x640, Kind::U32)
            );
            if let Some(f) = ON_OUTPUT.get() {
                f(run.0, run.1);
            }
        }
        match *run {
            (0, _) | (_, 0) => {}
            (3840, 2160) => write(block, 0x638, Kind::Bool, 0.0),
            _ => {
                write(block, 0x638, Kind::Bool, 1.0);
                write(block, 0x63C, Kind::U32, 3840.0);
                write(block, 0x640, Kind::U32, 2160.0);
            }
        }
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`larp_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    // SAFETY: the caller's.
    unsafe { hand_over(manager) };
    // The world LOD scale's hold (larpcity/larp#1937, ordering from #4079):
    // every frame, after the hand-over, so the frame that hands over a
    // change of `lod_scale` already holds the new value.
    lod_scale_once();
}

/// [`asking`]'s hand-over of a waiting change to the manager's set.
///
/// # Safety
/// As [`asking`].
unsafe fn hand_over(manager: usize) {
    #[cfg(feature = "diagnostics")]
    count::asked();
    if HDR_STEP.load(Ordering::Acquire) != STEP_DONE {
        // SAFETY: the caller's.
        unsafe { hdr_step(manager) };
    }
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    // SAFETY: our copy, BLOCK_SIZE bytes.
    let (given, live_frame_rate) = unsafe { give_queued(s, block) };
    if given.iter().any(|g| g.starts_with("lod_scale=") || g.starts_with("draw_scale=")) {
        let draw_scaled = draw_scale_value(&s.opts).is_some();
        // SAFETY: our copy, BLOCK_SIZE bytes.
        lod_want(unsafe { lod_asked(block, &s.opts, draw_scaled) });
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    // Clearing the cap also clears the clock override when the title has
    // supplied no value to write back to its settings block.
    if let Some((configured, title)) = live_frame_rate {
        if let Some(fps) = configured {
            larp_gpu::frame::apply_live_fps(Some(fps.round() as u32));
        } else {
            larp_gpu::frame::restore_title_fps(title.map(|v| v.round() as u32));
        }
    }
    if given.is_empty() {
        return;
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// The changes of ours waiting for the manager's update into `block`, a
/// copy of the current block for the manager's set ([`asking`]): what was
/// given, for the log, and the frame-rate cap's new value and the title's
/// own value if the cap was one.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn give_queued(s: &mut State, block: *mut u8) -> (Vec<String>, Option<(Option<f64>, Option<f64>)>) {
    let mut given = Vec::new();
    let mut live_frame_rate = None;
    let mut recalc_draw_scale = false;
    let keep = ADOPT.load(Ordering::Acquire);
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.key == "frame_rate" {
            live_frame_rate = Some((o.written(), o.title));
        }
        if o.def.target == Target::DrawScale {
            recalc_draw_scale = true;
            given.push(format!(
                "draw_scale={}",
                pick.map_or("default", |i| o.def.choices[i].text)
            ));
        } else if o.def.target.in_block()
            && let Some(v) = pick.map(|i| o.def.choices[i].value).or(o.title)
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            o.sync = keep;
            given.push(format!("{}={}", o.def.key, o.number(v)));
            if is_draw_scale_controlled(o.def.key) && pick.is_none() {
                recalc_draw_scale = true;
            }
        }
    }
    if recalc_draw_scale {
        let scale = draw_scale_value(&s.opts);
        // SAFETY: our copy, BLOCK_SIZE bytes.
        unsafe { apply_draw_scale(block, &s.opts, scale) };
        for o in s
            .opts
            .iter_mut()
            .filter(|o| is_draw_scale_controlled(o.def.key) && o.written().is_none())
        {
            o.sync = keep;
        }
    }
    (given, live_frame_rate)
}

/// Where the one-frame step of the title's HDR black level stands
/// ([`hdr_step`]).
static HDR_STEP: AtomicU8 = AtomicU8::new(STEP_WAITING);
/// For the world to draw.
const STEP_WAITING: u8 = 0;
/// Given with the level one step off; [`applying`] keeps the step.
const STEP_GIVEN: u8 = 1;
/// Applied; the level goes back at the next frame.
const STEP_BACK: u8 = 2;
const STEP_DONE: u8 = 3;
/// The black level the step went from.
static STEP_FROM: AtomicU32 = AtomicU32::new(0);

/// At some starts the title's HDR picture does not follow its HDR
/// settings: at 4 of 9 test starts it stayed darker (median about 33 nits
/// instead of 52, highlights no brighter than about 700 nits whatever the
/// peak brightness) until one of them changed, in its menu or ours. A set
/// of the same values the title takes as no change, and our own value put
/// back at the apply undoes a change of an option the settings file sets.
/// So once the world has drawn for two seconds, the black level goes one
/// step off for a frame and back, kept off at the apply ([`applying`]); in
/// the tests that brought the picture to its settings at once.
///
/// # Safety
/// As [`asking`].
unsafe fn hdr_step(manager: usize) {
    let step = HDR_STEP.load(Ordering::Acquire);
    if step == STEP_GIVEN || step == STEP_WAITING && !world_drawn() {
        return;
    }
    let Some(at) = black_level_at() else {
        HDR_STEP.store(STEP_DONE, Ordering::Release);
        return;
    };
    if step == STEP_WAITING && !larp_gpu::hdr::hdr_active() {
        HDR_STEP.store(STEP_DONE, Ordering::Release);
        return;
    }
    let Some(m) = state().as_ref().and_then(|s| s.manager) else {
        return;
    };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        return;
    }
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes, as in `asking`.
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    // SAFETY: our copy.
    let level = unsafe { read(block, at, Kind::U32) } as u32;
    let to = if step == STEP_WAITING {
        STEP_FROM.store(level, Ordering::Relaxed);
        HDR_STEP.store(STEP_GIVEN, Ordering::Release);
        stepped(level)
    } else {
        HDR_STEP.store(STEP_DONE, Ordering::Release);
        STEP_FROM.load(Ordering::Relaxed)
    };
    // SAFETY: our copy.
    unsafe { write(block, at, Kind::U32, f64::from(to)) };
    // SAFETY: as in `asking`.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    if changed & 1 == 0 {
        // Nothing pending, so no apply comes.
        HDR_STEP.store(STEP_DONE, Ordering::Release);
    }
    println!(
        "settings       the title's HDR picture: black level {level} -> {to} {}{}",
        if step == STEP_WAITING {
            "for a frame, so the picture takes its HDR settings"
        } else {
            "(back)"
        },
        if changed & 1 != 0 { "" } else { "; it took no change" }
    );
    drop(copy);
}

/// The black level one step off, within 0 to 100.
fn stepped(level: u32) -> u32 {
    if level < 100 { level + 1 } else { level - 1 }
}

/// Where the title's settings block holds its HDR black level.
fn black_level_at() -> Option<usize> {
    SETTINGS.iter().find(|s| s.key == "hdr_black_level").and_then(|s| match s.target {
        Target::Field { at, .. } => Some(at),
        _ => None,
    })
}

/// Whether the title has drawn its world for two seconds without a break.
fn world_drawn() -> bool {
    larp_gpu::world_drawn_for().is_some_and(|t| t >= std::time::Duration::from_secs(2))
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}
#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that set the one [`STATE`] run one at a time.
    static ONE_STATE: Mutex<()> = Mutex::new(());

    #[test]
    fn frame_rate_uses_the_effective_setting_and_keeps_the_title_default_separate() {
        let file = file::File::parse("[picture]\nframe_rate = 30\nframe_rate = 40\nframe_rate = 45\n");
        let mut opts = options(Path::new("settings.ini"), &file);
        let rate = opts.iter_mut().find(|o| o.def.key == "frame_rate").unwrap();
        rate.env = None;
        assert_eq!(rate.written(), Some(40.0));
        rate.env = Some(("60".to_owned(), 60.0));
        assert_eq!(rate.written(), Some(60.0));
        rate.env = Some(("40".to_owned(), 40.0));
        rate.running = parse(rate.def, "30").unwrap();
        assert_eq!(rate.written(), Some(40.0));
        rate.env = None;
        rate.title = Some(40.0);
        rate.running = parse(rate.def, "default").unwrap();
        assert_eq!(rate.written(), None);
        assert_eq!(rate.title, Some(40.0));
    }

    #[test]
    fn offline_screen_effects_use_the_runtime_file_and_override_precedence() {
        let file = file::File::parse(
            "[picture]\nvignette = on\nvignette = OFF\nvignette = typo\nheat_haze = off\nheat_haze = default\n",
        );
        let mut opts = options(Path::new("settings.ini"), &file);
        let vignette = opts.iter_mut().find(|o| o.def.key == "vignette").unwrap();
        vignette.env = None;
        assert_eq!(vignette.written(), Some(0.0));
        vignette.env = Some(("on".to_owned(), 1.0));
        assert_eq!(vignette.written(), Some(1.0));
        let haze = opts.iter_mut().find(|o| o.def.key == "heat_haze").unwrap();
        haze.env = None;
        assert_eq!(haze.written(), None);
    }

    #[test]
    fn panel_scale_env_takes_a_percent_or_a_factor_within_bounds() {
        let def = SETTINGS.iter().find(|d| d.target == Target::PanelScale).unwrap();
        assert_eq!(parse(def, "50%"), None);
        assert_eq!(parse(def, "default"), Some(None));
        assert!(file::default_text().contains("panel_scale = default\n"));
        for (text, factor) in [
            ("120", 1.2), ("120%", 1.2), ("1.2", 1.2), (" 75 % ", 0.75),
            ("0.75", 0.75), ("200", 2.0), ("2", 2.0), ("200%", 2.0),
        ] {
            assert_eq!(parse_panel_scale_env(text), Some(factor), "{text}");
        }
        for text in ["50", "74.99%", "200.01", "0.5", "3", "1.2%", "big", "", "NaN", "inf"] {
            assert_eq!(parse_panel_scale_env(text), None, "{text}");
        }
    }

    #[test]
    fn panel_scale_menu_saves_resets_and_respects_the_environment() {
        use larp_gpu::overlay::panel_scale;
        use std::fs;

        // Isolate the menu state and environment from concurrent settings tests.
        const CHILD: &str = "LARP_TEST_PANEL_SCALE";
        let Ok(case) = std::env::var(CHILD) else {
            for value in ["50", "1.236"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                    .env(CHILD, value)
                    .env("LARP_PANEL_SCALE", value)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed;"),
                    "{stdout}{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };

        let path = std::env::temp_dir().join(format!("larp-panel-{}.ini", std::process::id()));
        let text = "[picture]\nfirst_person_fov = 91\npanel_scale = 75%\n";
        fs::write(&path, text).unwrap();
        load(path.clone());
        let press = |action| {
            assert!(input(action, true));
            input(0, false);
        };
        let row = SETTINGS.iter()
            .filter(|s| s.page == larp_game::settings::Page::Picture && !s.at_launch() && !s.ini_only())
            .position(|s| s.target == Target::PanelScale)
            .unwrap();
        press(TOGGLE);
        for _ in 0..row {
            press(DOWN);
        }
        if case == "50" {
            // An invalid override leaves the saved choice editable.
            assert_eq!(panel_scale(), 75);
            for (label, percent) in [
                ("100%", 100), ("125%", 125), ("150%", 150), ("200%", 200), ("default", 100), ("75%", 75),
            ] {
                press(CONFIRM);
                press(RIGHT);
                press(CONFIRM);
                assert_eq!(panel_scale(), percent);
                assert_eq!(fs::read_to_string(&path).unwrap(), text.replace("75%", label));
                assert!(!QUEUED.load(Ordering::Acquire));
            }
        } else {
            assert_eq!(panel_scale(), 124);
            press(CONFIRM);
            press(RIGHT);
            press(CONFIRM);
            assert_eq!(panel_scale(), 124);
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }
        press(TOGGLE);
        assert_eq!(first_person_fov(), Some(91.0));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn hdr_paper_white_setting_reaches_the_hud_at_once() {
        let def = SETTINGS.iter().find(|d| d.target == Target::HdrPaperWhite).unwrap();
        assert!(file::default_text().contains("hdr_paper_white = default\n"));
        assert_eq!(parse(def, "190"), None);
        if std::env::var_os("LARP_HDR_PAPER_WHITE").is_some() || std::env::var_os("DARNER_HDR_PAPER_WHITE").is_some() {
            return;
        }
        for (text, nits) in [("203", 203.0), ("80", 80.0), ("default", 150.0)] {
            let pick = parse(def, text).unwrap();
            ours(def.target, pick.map(|i| def.choices[i].value));
            assert_eq!(larp_gpu::hdr::paper_white(), nits, "{text}");
        }
    }

    #[test]
    fn first_person_fov_has_a_native_default_and_whole_degree_choices() {
        let def = SETTINGS.iter().find(|s| s.key == "first_person_fov").unwrap();
        assert_eq!(def.target, Target::FirstPersonFov);
        assert!(!def.target.in_block());
        assert_eq!(def.when, When::Now);
        assert_eq!(parse(def, "default"), Some(None));
        assert!(file::default_text().contains("first_person_fov = default\n"));
        assert_eq!(file::values(def), "default, 70 to 120");
        for (i, value) in (70..=120).enumerate() {
            assert_eq!(parse(def, &value.to_string()), Some(Some(i)));
            assert_eq!(def.choices[i].value, f64::from(value));
        }
        assert_eq!(parse(def, "90.0"), parse(def, "90"));
        for invalid in ["", "0", "69", "121", "90.5", "NaN", "inf"] {
            assert_eq!(parse(def, invalid), None);
        }
    }

    #[test]
    fn game_default_is_a_display_label_only_for_the_upscaler() {
        for (key, expected) in [("upscaler", "Game Default (TAAU)"), ("reflex", "off")] {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            let i = def.choices.iter().position(|choice| choice.text == "off").unwrap();
            let opt = Opt { def, wanted: Some(i), running: Some(i), queued: None, title: None, env: None, put: None, current: None, copies: None, syncing: None, sync: false, changed: 0 };
            assert_eq!(opt.text(Some(i)), expected);
            assert_eq!(opt.def.choices[i].text, "off");
        }
    }

    /// The hold writes only when the title's value differs from what was
    /// asked for: a correction says its line once, an equal value and a run
    /// with nothing asked for are silent, and the log stops at sixteen.
    #[test]
    fn the_lod_hold_corrects_only_a_differing_value_and_says_it_sixteen_times() {
        let mut cell = 1.0f32.to_bits();
        let at = std::ptr::addr_of_mut!(cell) as usize;
        // SAFETY: `cell` lives for the whole test.
        let read = || unsafe { (at as *const u32).read_volatile() };
        // The title's LOD start-up stored 1.0: the asked 2.0 goes back, once.
        assert_eq!(lod_hold(2.0f32.to_bits(), at), Some(1.0f32.to_bits()));
        assert_eq!(f32::from_bits(read()), 2.0);
        // Already the asked value: nothing written, nothing said.
        assert_eq!(lod_hold(2.0f32.to_bits(), at), None);
        // Nothing asked for: the title's own value stays as it is.
        assert_eq!(lod_hold(0, at), None);
        assert_eq!(f32::from_bits(read()), 2.0);
        // No global installed yet: nothing.
        assert_eq!(lod_hold(2.0f32.to_bits(), 0), None);
        let said = AtomicU8::new(0);
        for i in 0..16 {
            assert!(lod_say(&said), "line {i}");
        }
        assert_eq!(said.load(Ordering::Relaxed), 16);
        assert!(!lod_say(&said), "sixteen lines a run");
    }

    #[test]
    fn the_output_settles_once_and_a_fallback_holds_at_later_applies() {
        let (width_at, height_at) = SETTINGS
            .iter()
            .find_map(|d| match d.target {
                Target::OutputSize {
                    width_at,
                    height_at,
                } => Some((width_at, height_at)),
                _ => None,
            })
            .unwrap();
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let size = |b: *mut u8| unsafe {
            (
                read(b, width_at, Kind::U32) as u32,
                read(b, height_at, Kind::U32) as u32,
            )
        };
        let put = |b: *mut u8, (w, h): (u32, u32)| unsafe {
            write(b, width_at, Kind::U32, f64::from(w));
            write(b, height_at, Kind::U32, f64::from(h));
        };

        // 16:10 asked for, the patches declined: 2560x1440, and still at a
        // later apply that puts the environment's 2560x1600 back.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (2560, 1600));
        unsafe { settle_output(b, (width_at, height_at), true, &mut run, || false) };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((2560, 1440), true, (2560, 1440))
        );
        put(b, (2560, 1600));
        unsafe {
            settle_output(b, (width_at, height_at), false, &mut run, || {
                panic!("asked once")
            })
        };
        assert_eq!((run.size, size(b)), ((2560, 1440), (2560, 1440)));

        // The patches in: 16:10 stays.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (2560, 1600));
        unsafe { settle_output(b, (width_at, height_at), true, &mut run, || true) };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((2560, 1600), false, (2560, 1600))
        );

        // A listed size: the patches are not asked about.
        let mut run = RunOutput {
            size: (0, 0),
            fell_back: false,
        };
        put(b, (1920, 1080));
        unsafe {
            settle_output(b, (width_at, height_at), true, &mut run, || {
                panic!("not asked")
            })
        };
        assert_eq!(
            (run.size, run.fell_back, size(b)),
            ((1920, 1080), false, (1920, 1080))
        );
    }

    #[test]
    fn an_unlisted_size_without_the_patches_falls_back_to_the_listed_one_inside() {
        assert_eq!(listed_within(2560, 1600), (2560, 1440));
        assert_eq!(listed_within(3840, 2400), (3840, 2160));
        assert_eq!(listed_within(1920, 1200), (1920, 1080));
        assert_eq!(listed_within(1680, 1050), (1664, 936));
        assert_eq!(listed_within(1280, 800), (1280, 720));
        assert_eq!(listed_within(800, 600), (1280, 720));
    }

    #[test]
    fn bom_is_not_part_of_a_section_or_the_first_key() {
        use larp_game::settings::Page;
        let mut file = file::File::parse("\u{feff}hdr = on\n[picture]\nb = 1\n");
        let first = file.entries().next().unwrap();
        assert_eq!((first.line, first.key, first.value), (1, "hdr", "on"));
        file.set("hdr", "off", Page::Picture);
        assert_eq!(file.text(), "\u{feff}hdr = off\n[picture]\nb = 1\n");
        let mut file = file::File::parse("\u{feff}[picture]\r\na = 1\r\n");
        file.set("b", "2", Page::Picture);
        assert_eq!(file.text(), "\u{feff}[picture]\r\na = 1\r\nb = 2\r\n");
        assert_eq!(file::File::parse("\u{feff}; comment\n").strays().count(), 0);
        assert_eq!(file::File::parse("plain = text\n").text(), "plain = text\n");
    }

    #[test]
    fn menu_preserves_unreadable_settings_and_merges_after_recovery() {
        use std::fs;
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("larp-ini-{}-{unique}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("settings.ini");
        let def = SETTINGS.iter().find(|s| s.target == Target::FirstPersonFov).unwrap();
        let mut parsed = file::File::parse("");
        for bytes in [b"\xff\xfeh\0d\0r\0".as_slice(), b"h\0d\0r\0", b"; \xe9"] {
            fs::write(&path, bytes).unwrap();
            assert!(save_choice(&path, &mut parsed, def, "85").is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }

        let actual = "\u{feff}[picture]\r\n; keep this\r\nhdr = on\r\nfirst_person_fov = 80\r\n";
        fs::write(&path, actual).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            assert!(save_choice(&path, &mut parsed, def, "85").is_err());
            drop(lock);
            assert_eq!(fs::read_to_string(&path).unwrap(), actual);
        }
        save_choice(&path, &mut parsed, def, "85").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), actual.replace("80", "85"));
        assert!(save(&path, Some(actual), "stale").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), actual.replace("80", "85"));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_file(&path).unwrap();
        save(&path, None, actual).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), actual);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ray_reconstruction_changes_live_and_saves_from_picture_menu() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let def = SETTINGS.iter().find(|setting| setting.target == Target::RayReconstruction).unwrap();
        let path = std::env::temp_dir().join(format!("larp-rr-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nray_reconstruction = off\n";
        let off = parse(def, "off").unwrap();
        let on = parse(def, "on").unwrap();
        *state() = Some(State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts: vec![Opt { def, wanted: off, running: off, queued: None, title: None, env: None, put: None, current: None, copies: None, syncing: None, sync: false, changed: 0 }],
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
            to_copies: Vec::new(),
            generation: 0,
        });
        ours(def.target, Some(0.0));

        let press = |action| {
            assert!(input(action, true));
            input(0, false);
        };
        press(TOGGLE);
        press(CONFIRM);
        press(RIGHT);
        press(CONFIRM);
        assert!(larp_gpu::rr::asked());
        assert_eq!(state().as_ref().unwrap().opts[0].running, on);
        assert!(std::fs::read_to_string(&path).unwrap().contains("ray_reconstruction = on"));

        press(CONFIRM);
        press(LEFT);
        press(CONFIRM);
        assert!(!larp_gpu::rr::asked());
        assert_eq!(state().as_ref().unwrap().opts[0].running, off);
        assert!(std::fs::read_to_string(&path).unwrap().contains("ray_reconstruction = off"));

        press(TOGGLE);
        *state() = None;
        larp_gpu::rr::ask(None);
        std::fs::remove_file(path).unwrap();
    }

    fn opt(key: &str, wanted: Pick) -> Opt {
        let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
        Opt { def, wanted, running: wanted, queued: None, title: None, env: None, put: None, current: None, copies: None, syncing: None, sync: false, changed: 0 }
    }

    fn with_state(name: &str, contents: &str, opts: Vec<Opt>, live: bool) -> PathBuf {
        let path = std::env::temp_dir().join(format!("larp-{name}-{}.ini", std::process::id()));
        *state() = Some(State {
            path: path.clone(),
            file: file::File::parse(contents),
            opts,
            menu: menu::Menu::default(),
            manager: None,
            live,
            applied: false,
            to_copies: Vec::new(),
            generation: 0,
        });
        path
    }

    #[test]
    fn a_set_through_the_api_is_the_menus_change() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let contents = "[untested]\nwater_quality = default\n";
        let quality = |path: &Path| std::fs::read_to_string(path).unwrap();

        // F10's way: the same `change`, by the menu's index scheme.
        let path = with_state("api-menu", contents, vec![opt("water_quality", None)], true);
        let high = parse(SETTINGS.iter().find(|d| d.key == "water_quality").unwrap(), "high").unwrap();
        {
            let mut guard = state();
            let s = guard.as_mut().unwrap();
            change(s, 0, high, "menu");
        }
        let by_menu = quality(&path);
        std::fs::remove_file(&path).unwrap();

        let path = with_state("api-set", contents, vec![opt("water_quality", None)], true);
        let before = revision();
        assert_eq!(set("water_quality", high, "test"), Ok(When::Now));
        assert!(revision() > before);
        assert_eq!(quality(&path), by_menu);
        assert!(by_menu.contains("water_quality = high"));
        let listing = option("water_quality").unwrap();
        assert_eq!((listing.wanted, listing.value, listing.text.as_str()), (high, Some(2.0), "high"));
        // Queued for the manager's update, as F10's change is.
        assert_eq!(state().as_ref().unwrap().opts[0].queued, Some(high));

        // The same value again changes nothing.
        let same = revision();
        assert_eq!(set("water_quality", high, "test"), Ok(When::Now));
        assert_eq!(revision(), same);

        assert_eq!(set("water_quality", Some(4), "test"), Err(SetError::NoChoice));
        assert_eq!(set("no_such_key", None, "test"), Err(SetError::Unknown));
        assert_eq!(set("water_quality", None, "test"), Ok(When::Now));
        assert!(quality(&path).contains("water_quality = default"));
        assert_eq!(listed().len(), 1);
        *state() = None;
        QUEUED.store(false, Ordering::Release);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_api_refuses_what_the_menu_refuses() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(set("water_quality", None, "test"), Err(SetError::NotLoaded));
        let mut fixed = opt("frame_rate", None);
        fixed.env = Some(("30".to_owned(), 30.0));
        let path = with_state(
            "api-refused",
            "",
            vec![opt("resolution", None), opt("frame_warp", None), fixed, opt("gamma", None)],
            false,
        );
        assert_eq!(set("resolution", Some(0), "test"), Err(SetError::NotListed));
        assert_eq!(set("frame_warp", Some(1), "test"), Err(SetError::NotListed));
        assert_eq!(set("frame_rate", Some(0), "test"), Err(SetError::Fixed("LARP_FRAME_RATE")));
        let keys: Vec<&str> = listed().iter().map(|l| l.def.key).collect();
        assert_eq!(keys, ["frame_rate", "gamma"]);
        let fr = option("frame_rate").unwrap();
        assert_eq!((fr.fixed_by, fr.value), (Some("LARP_FRAME_RATE"), Some(30.0)));
        // Without the hook of the manager's update a change of the block waits for the next start.
        assert!(matches!(set("gamma", Some(3), "test"), Ok(When::Start(_))));
        assert!(option("gamma").unwrap().text == "3");
        assert!(!path.exists() || std::fs::remove_file(&path).is_ok());
        *state() = None;
    }

    #[test]
    fn default_stands_for_the_layers_value_or_the_titles() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut gamma = opt("gamma", None);
        gamma.title = Some(15.0);
        let _ = with_state("api-default", "", vec![opt("upscaler_sharpening", None), gamma, opt("taa", None)], true);
        let sharp = option("upscaler_sharpening").unwrap();
        assert_eq!((sharp.value, sharp.default_text.as_str()), (Some(0.2), "default (0.2)"));
        let gamma = option("gamma").unwrap();
        assert_eq!((gamma.value, gamma.default_text.as_str()), (Some(15.0), "title (15)"));
        // The title's value before its first apply is not known.
        assert_eq!(option("taa").unwrap().value, None);
        *state() = None;
    }

    #[test]
    fn a_change_the_titles_menu_commits_is_kept() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let water = SETTINGS.iter().find(|d| d.key == "water_quality").unwrap();
        let Target::Field { at, kind } = water.target else { panic!() };
        let low = parse(water, "low").unwrap();
        let mut fixed = opt("lod_scale", Some(3));
        fixed.env = Some(("1".to_owned(), 1.0));
        let path = with_state(
            "adopt",
            "[untested]\nwater_quality = low\n",
            vec![opt("water_quality", low), opt("taa", None), fixed],
            true,
        );
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = block.as_mut_ptr();
        let field = |b: *mut u8| unsafe { read(b, at, kind) };
        let set_field = |b: *mut u8, v: f64| unsafe { write(b, at, kind, v) };
        let wanted = || state().as_ref().unwrap().opts[0].wanted;
        let saved = |path: &Path| {
            save_now();
            std::fs::read_to_string(path).unwrap()
        };
        adopt_title_changes();
        // The title's menu opens: it copies the current block.
        let opened = |b: *mut u8| title_menu_opened(Some(unsafe { std::slice::from_raw_parts(b, BLOCK_SIZE) }));

        // The first apply never adopts: the title's saved 3 becomes ours, low.
        set_field(b, 3.0);
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (0.0, low));
        // A copy of the current block, ours in it: nothing to adopt.
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (0.0, low));

        // The title's menu opens (its copy holds low) and commits high: kept.
        opened(b);
        set_field(b, 2.0);
        let before = revision();
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (2.0, Some(2)));
        assert!(revision() > before);
        assert!(saved(&path).contains("water_quality = high"));

        // A value no choice has: `default`, the title's own, which stays.
        opened(b);
        set_field(b, 5.0);
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (5.0, None));
        assert!(saved(&path).contains("water_quality = default"));

        // Ours changed while the title's menu was open (F10 or the native
        // menu): its copy carries the old value back at its close, which is
        // not the player's.
        assert_eq!(set("water_quality", low, "test"), Ok(When::Now));
        opened(b);
        {
            let mut guard = state();
            let o = &mut guard.as_mut().unwrap().opts[0];
            assert_eq!(o.copies, Some(5.0));
            o.running = o.queued.take().unwrap();
        }
        set_field(b, 0.0);
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (0.0, low));
        set_field(b, 5.0);
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (0.0, low));

        // A variable fixes lod_scale: never adopted.
        let Target::Field { at: lod_at, kind: lod_kind } = SETTINGS.iter().find(|d| d.key == "lod_scale").unwrap().target else {
            panic!()
        };
        unsafe { write(b, lod_at, lod_kind, 4.0) };
        unsafe { applying(b) };
        assert_eq!(unsafe { read(b, lod_at, lod_kind) }, 1.0);

        // Without the switch ours is put back, as before.
        ADOPT.store(false, Ordering::Release);
        opened(b);
        set_field(b, 3.0);
        unsafe { applying(b) };
        assert_eq!((field(b), wanted()), (0.0, low));

        *state() = None;
        QUEUED.store(false, Ordering::Release);
        let _ = std::fs::remove_file(&path);
    }

    /// The title's settings manager and its settings menu as far as a change
    /// around the menu's close needs them (findings: the menu's open copies
    /// the current block into the copy it puts back and the working copy
    /// from it; its close commits the working copy through the manager's
    /// set when it differs from the current block; the player's NO in the
    /// save dialog puts the open copy back into the working copy and sets
    /// it; the set takes nothing equal to the current block).
    struct Title {
        current: Vec<u8>,
        working: Vec<u8>,
        at_open: Vec<u8>,
    }

    impl Title {
        fn new(fields: &[(&str, f64)]) -> Title {
            let mut current = vec![0u8; BLOCK_SIZE];
            for &(key, v) in fields {
                let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
                unsafe { put(current.as_mut_ptr(), def.target, v) };
            }
            Title {
                working: current.clone(),
                at_open: current.clone(),
                current,
            }
        }

        /// The manager's set and, when it took the block, the update's apply.
        fn set(&mut self, block: &[u8]) {
            if block == self.current.as_slice() {
                return;
            }
            let mut b = block.to_vec();
            unsafe { applying(b.as_mut_ptr()) };
            self.current = b;
        }

        /// The boot apply: ours in, the title's own read.
        fn boot(&mut self) {
            let mut b = self.current.clone();
            unsafe { applying(b.as_mut_ptr()) };
            self.current = b;
        }

        fn open(&mut self) {
            self.at_open = self.current.clone();
            self.working = self.at_open.clone();
            title_menu_opened(Some(&self.at_open));
        }

        /// The manager's update condition gives the changes of ours.
        fn give(&mut self) {
            let mut b = self.current.clone();
            {
                let mut guard = state();
                unsafe { give_queued(guard.as_mut().unwrap(), b.as_mut_ptr()) };
            }
            QUEUED.store(false, Ordering::Release);
            self.set(&b);
        }

        /// What larp-nativemenu does at the open menu's update (the same
        /// function, on the model's copies).
        fn keep_in_step(&mut self) -> Vec<&'static str> {
            let copies = [self.working.as_mut_ptr(), self.at_open.as_mut_ptr()];
            let applied = unsafe { keep_copies_in_step(&copies) };
            applied.iter().map(|a| a.key).collect()
        }

        /// The menu's close: the save dialog when the working copy differs
        /// from the current block, answered `yes` or not.
        fn close(&mut self, yes: bool) -> bool {
            let dialog = self.working != self.current;
            if dialog && !yes {
                self.working = self.at_open.clone();
            }
            let working = self.working.clone();
            self.set(&working);
            dialog
        }

        fn get(&self, key: &str) -> f64 {
            let def = SETTINGS.iter().find(|d| d.key == key).unwrap();
            unsafe { super::get(self.current.as_ptr(), def.target).unwrap() }
        }
    }

    fn pick_of(key: &str, text: &str) -> Pick {
        parse(SETTINGS.iter().find(|d| d.key == key).unwrap(), text).unwrap()
    }

    /// FINDING A of the live check (2026-12-12): ours in the block when the
    /// title's menu opened, the option set to `default` while it was open
    /// (on the native row, or in F10: the same `change`), the menu closed
    /// with NO or YES in its save dialog. Its copies carry our earlier value
    /// back; that must never become the title's own value.
    #[test]
    fn the_titles_menu_never_teaches_the_titles_value_from_a_copy_of_ours() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let titles = [
            ("motion_blur", 1.0),
            ("motion_blur_limit", 16.0),
            ("water_quality", 4.0),
        ];
        for yes in [false, true] {
            let path = with_state(
                "carried-back",
                "",
                vec![
                    opt("motion_blur", pick_of("motion_blur", "off")),
                    opt("motion_blur_limit", pick_of("motion_blur_limit", "4")),
                    opt("water_quality", pick_of("water_quality", "low")),
                ],
                true,
            );
            adopt_title_changes();
            let mut t = Title::new(&titles);
            t.boot();
            assert_eq!(
                (
                    t.get("motion_blur"),
                    t.get("motion_blur_limit"),
                    t.get("water_quality")
                ),
                (0.0, 4.0, 0.0)
            );

            t.open();
            // The native row and F10 set default while the menu is open.
            assert_eq!(set("motion_blur", None, "native menu"), Ok(When::Reset));
            assert_eq!(set("water_quality", None, "native menu"), Ok(When::Now));
            {
                let mut guard = state();
                let s = guard.as_mut().unwrap();
                change(s, 1, None, "menu");
            }
            t.give();
            assert_eq!(
                (
                    t.get("motion_blur"),
                    t.get("motion_blur_limit"),
                    t.get("water_quality")
                ),
                (1.0, 16.0, 4.0)
            );

            // Without the native menu's update in between (the menu closed
            // before it ran): the save dialog, and either answer brings our
            // earlier values back. The title's own are put back.
            assert!(t.close(yes), "the dialog");
            assert_eq!(
                (
                    t.get("motion_blur"),
                    t.get("motion_blur_limit"),
                    t.get("water_quality")
                ),
                (1.0, 16.0, 4.0),
                "yes: {yes}"
            );
            for (key, text) in [
                ("motion_blur", "title (on)"),
                ("motion_blur_limit", "title (16)"),
                ("water_quality", "title (4)"),
            ] {
                let l = option(key).unwrap();
                assert_eq!(
                    (l.wanted, l.default_text.as_str()),
                    (None, text),
                    "{key}, yes: {yes}"
                );
            }
            // The next give of `default` gives the title's own value.
            assert_eq!(
                set(
                    "water_quality",
                    pick_of("water_quality", "high"),
                    "native menu"
                ),
                Ok(When::Now)
            );
            assert_eq!(set("water_quality", None, "native menu"), Ok(When::Now));
            t.give();
            assert_eq!(t.get("water_quality"), 4.0);

            // The player's own change in the title's rows at `default` is
            // still the title's value (the menu opened with no value of ours
            // in the field).
            t.open();
            let def = SETTINGS
                .iter()
                .find(|d| d.key == "motion_blur_limit")
                .unwrap();
            unsafe { put(t.working.as_mut_ptr(), def.target, 8.0) };
            assert!(t.close(yes));
            let expected = if yes {
                (8.0, "title (8)")
            } else {
                (16.0, "title (16)")
            };
            assert_eq!(
                (
                    t.get("motion_blur_limit"),
                    option("motion_blur_limit").unwrap().default_text.as_str()
                ),
                expected
            );

            ADOPT.store(false, Ordering::Release);
            *state() = None;
            QUEUED.store(false, Ordering::Release);
            let _ = take_applied();
            let _ = std::fs::remove_file(&path);
        }
    }

    /// With the native menu's update between a change and the close, the
    /// menu's copies hold the applied values of ours: no difference from
    /// them at the close (no save dialog from them), and NO or YES keeps
    /// them.
    #[test]
    fn the_menus_copies_kept_in_step_with_changes_of_ours() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for yes in [false, true] {
            let path = with_state(
                "in-step",
                "",
                vec![
                    opt("motion_blur", None),
                    opt("water_quality", pick_of("water_quality", "low")),
                    opt("gamma", None),
                ],
                true,
            );
            adopt_title_changes();
            let _ = take_applied();
            let mut t = Title::new(&[
                ("motion_blur", 1.0),
                ("water_quality", 4.0),
                ("gamma", 15.0),
            ]);
            t.boot();
            t.open();

            // Set by the native row: off, then a file value to default.
            assert_eq!(
                set("motion_blur", pick_of("motion_blur", "off"), "native menu"),
                Ok(When::Reset)
            );
            assert_eq!(set("water_quality", None, "native menu"), Ok(When::Now));
            t.give();
            let mut kept = t.keep_in_step();
            kept.sort_unstable();
            assert_eq!(kept, ["motion_blur", "water_quality"]);
            // Set by F10 while the menu is open: the same.
            {
                let mut guard = state();
                change(guard.as_mut().unwrap(), 0, None, "menu");
            }
            t.give();
            assert_eq!(t.keep_in_step(), ["motion_blur"]);
            assert!(t.keep_in_step().is_empty(), "taken once");

            assert!(!t.close(yes), "no difference from changes of ours");
            assert_eq!((t.get("motion_blur"), t.get("water_quality")), (1.0, 4.0));

            // A change of the player's in the title's own rows still raises
            // it, and only that change is the menu's.
            t.open();
            assert_eq!(
                set(
                    "water_quality",
                    pick_of("water_quality", "high"),
                    "native menu"
                ),
                Ok(When::Now)
            );
            t.give();
            t.keep_in_step();
            let def = SETTINGS.iter().find(|d| d.key == "gamma").unwrap();
            unsafe { put(t.working.as_mut_ptr(), def.target, 17.0) };
            assert!(t.close(yes));
            assert_eq!(t.get("water_quality"), 2.0, "ours, either answer");
            assert_eq!(t.get("gamma"), if yes { 17.0 } else { 15.0 });

            // Values applied while the menu is closed are for no copy: the
            // next open makes its copies from the current block.
            assert_eq!(set("water_quality", None, "native menu"), Ok(When::Now));
            t.give();
            t.open();
            assert!(t.keep_in_step().is_empty());

            ADOPT.store(false, Ordering::Release);
            *state() = None;
            QUEUED.store(false, Ordering::Release);
            let _ = std::fs::remove_file(&path);
        }
        // Without the adopt rule nothing is kept for a menu.
        let path = with_state("in-step-off", "", vec![opt("water_quality", None)], true);
        let mut t = Title::new(&[("water_quality", 4.0)]);
        t.boot();
        assert_eq!(
            set(
                "water_quality",
                pick_of("water_quality", "low"),
                "native menu"
            ),
            Ok(When::Now)
        );
        t.give();
        assert!(take_applied().is_empty());
        *state() = None;
        QUEUED.store(false, Ordering::Release);
        let _ = std::fs::remove_file(&path);
    }

    /// Review, scenario A: a value the menu's copies took after the menu
    /// opened. Ours 4 over the title's 16 at the open; 8 set and synced into
    /// the copies; then `default` (the block gets 16) and the menu closed
    /// before its next update: its copies carry 8 back, which is not the
    /// title's own value.
    #[test]
    fn a_value_the_copies_took_after_the_open_is_no_title_value() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for yes in [false, true] {
            let path = with_state(
                "copies-later",
                "",
                vec![opt("motion_blur_limit", pick_of("motion_blur_limit", "4"))],
                true,
            );
            adopt_title_changes();
            let mut t = Title::new(&[("motion_blur_limit", 16.0)]);
            t.boot();
            t.open();
            assert_eq!(set("motion_blur_limit", pick_of("motion_blur_limit", "8"), "native menu"), Ok(When::Now));
            t.give();
            assert_eq!(t.keep_in_step(), ["motion_blur_limit"]);
            assert_eq!(set("motion_blur_limit", None, "native menu"), Ok(When::Now));
            t.give();
            assert_eq!(t.get("motion_blur_limit"), 16.0);
            // Closed before the next update: the copies still hold 8.
            assert!(t.close(yes));
            assert_eq!(t.get("motion_blur_limit"), 16.0, "yes: {yes}");
            let l = option("motion_blur_limit").unwrap();
            assert_eq!((l.wanted, l.default_text.as_str()), (None, "title (16)"), "yes: {yes}");

            ADOPT.store(false, Ordering::Release);
            *state() = None;
            QUEUED.store(false, Ordering::Release);
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Review, scenario B: the title's own value the menu opened with,
    /// chosen again by the player after a change of ours went into the
    /// copies, is the player's change and is kept.
    #[test]
    fn the_players_choice_of_the_value_at_the_open_is_kept() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let path = with_state("copies-choice", "", vec![opt("gamma", None)], true);
        adopt_title_changes();
        let mut t = Title::new(&[("gamma", 16.0)]);
        t.boot();
        t.open();
        assert_eq!(set("gamma", pick_of("gamma", "17"), "native menu"), Ok(When::Now));
        t.give();
        assert_eq!(t.keep_in_step(), ["gamma"]);
        let def = SETTINGS.iter().find(|d| d.key == "gamma").unwrap();
        unsafe { put(t.working.as_mut_ptr(), def.target, 16.0) };
        assert!(t.close(true));
        assert_eq!(t.get("gamma"), 16.0);
        assert_eq!(option("gamma").unwrap().wanted, pick_of("gamma", "16"));
        save_now();
        assert!(std::fs::read_to_string(&path).unwrap().contains("gamma = 16"));

        ADOPT.store(false, Ordering::Release);
        *state() = None;
        QUEUED.store(false, Ordering::Release);
        let _ = std::fs::remove_file(&path);
    }

    /// Review, finding 4: an apply of ours between the title's copy at the
    /// open and the layer hearing of the open (the apply runs on its own
    /// thread) is not lost: the copy lacks it, so it is kept for the copies.
    #[test]
    fn an_apply_between_the_titles_copy_and_the_open_reaches_the_copies() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for yes in [false, true] {
            let path = with_state(
                "copies-open",
                "",
                vec![opt("water_quality", pick_of("water_quality", "low"))],
                true,
            );
            adopt_title_changes();
            let mut t = Title::new(&[("water_quality", 4.0)]);
            t.boot();
            // The title's open copies the current block (low) ...
            t.at_open = t.current.clone();
            t.working = t.at_open.clone();
            // ... a change of ours is applied meanwhile ...
            assert_eq!(set("water_quality", pick_of("water_quality", "high"), "native menu"), Ok(When::Now));
            t.give();
            assert_eq!(t.get("water_quality"), 2.0);
            // ... and then the layer hears of the open, with that copy.
            title_menu_opened(Some(&t.at_open));
            assert_eq!(t.keep_in_step(), ["water_quality"]);
            assert!(!t.close(yes), "the copies hold ours: no difference");
            assert_eq!(t.get("water_quality"), 2.0);
            assert_eq!(option("water_quality").unwrap().wanted, pick_of("water_quality", "high"));

            ADOPT.store(false, Ordering::Release);
            *state() = None;
            QUEUED.store(false, Ordering::Release);
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Review, finding 5: changes are written in any order from different
    /// threads, and a change written late never replaces a later one of the
    /// same option; each write changes its own option only (F10's way).
    #[test]
    fn an_older_change_never_replaces_a_newer_one() {
        let path = std::env::temp_dir().join(format!("larp-in-order-{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let def = |key: &str| SETTINGS.iter().find(|d| d.key == key).unwrap();
        let choice = |key: &str, value: &'static str, revision: u64| FileChoice {
            path: path.clone(),
            def: def(key),
            value,
            revision,
            fallback: "[untested]\n".to_owned(),
        };
        assert_eq!(choice("water_quality", "high", u64::MAX - 1).write(None).unwrap(), true);
        assert_eq!(choice("water_quality", "low", u64::MAX - 2).write(None).unwrap(), false);
        // Another option's older change is no older value of this one.
        assert_eq!(choice("taa", "off", u64::MAX - 3).write(None).unwrap(), true);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("water_quality = high") && text.contains("taa = off"), "{text}");
        // Onto the file's latest text: an edit made beside it stays.
        std::fs::write(&path, text.replace("[untested]", "[untested]\n; kept")).unwrap();
        assert_eq!(choice("water_quality", "ultra", u64::MAX).write(None).unwrap(), true);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("; kept") && text.contains("water_quality = ultra"), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    /// Review of the 0.7.0 port: a file that is gone is written again from
    /// the text last written, so a text taken before another option's write
    /// (F10's held file, a change's fallback) does not bring that option's
    /// older value back.
    #[test]
    fn a_missing_file_comes_back_with_every_written_change() {
        let path = std::env::temp_dir().join(format!("larp-recreate-{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let def = |key: &str| SETTINGS.iter().find(|d| d.key == key).unwrap();
        let choice = |key: &str, value: &'static str, revision: u64| FileChoice {
            path: path.clone(),
            def: def(key),
            value,
            revision,
            fallback: "[untested]\ntaa = on\n".to_owned(),
        };
        // F10's held text, read before the other option's write.
        let mut held = file::File::parse("[untested]\ntaa = on\n");
        assert_eq!(choice("taa", "off", 1).write(None).unwrap(), true);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(choice("water_quality", "high", 2).write(Some(&mut held)).unwrap(), true);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("taa = off") && text.contains("water_quality = high"), "{text}");
        assert!(held.text().contains("taa = off"), "{}", held.text());
        // The same from a change's own fallback.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(choice("water_quality", "low", 3).write(None).unwrap(), true);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("taa = off") && text.contains("water_quality = low"), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    /// Review, finding 5: a change's file write needs no settings' lock
    /// ([`set`] lets it go first): it finishes while another thread holds
    /// the lock.
    #[test]
    fn a_changes_file_write_needs_no_settings_lock() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let path = with_state("set-unlocked", "", vec![opt("water_quality", None)], true);
        let _ = std::fs::remove_file(&path);
        let held = state();
        let choice = FileChoice::of(held.as_ref().unwrap(), 0, pick_of("water_quality", "high"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(choice.write(None).map_err(|e| e.to_string()));
        });
        let written = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(written, Ok(Ok(true)), "written while the lock is held elsewhere");
        drop(held);
        assert!(std::fs::read_to_string(&path).unwrap().contains("water_quality = high"));
        *state() = None;
        let _ = std::fs::remove_file(&path);
    }

    /// As F10's change since 0.7.0: a [`set`] whose file write fails changes
    /// nothing (and can be asked again); one that a later change of the same
    /// option overtook leaves that one standing.
    #[test]
    fn a_set_changes_nothing_unless_written_and_not_overtaken() {
        let _one = ONE_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let high = pick_of("water_quality", "high");
        // A folder where the file should be: it cannot be read or replaced.
        let path = with_state("set-unwritable", "", vec![opt("water_quality", None)], true);
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir_all(&path).unwrap();
        assert_eq!(set("water_quality", high, "test"), Err(SetError::NotWritten));
        {
            let guard = state();
            let o = &guard.as_ref().unwrap().opts[0];
            assert_eq!((o.wanted, o.queued, o.changed), (None, None, 0));
        }
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(set("water_quality", high, "test"), Ok(When::Now));
        assert_eq!(state().as_ref().unwrap().opts[0].wanted, high);
        let _ = std::fs::remove_file(&path);

        // A later change of the option was made while this one was written.
        let path = with_state("set-overtaken", "", vec![opt("water_quality", None)], true);
        state().as_mut().unwrap().opts[0].changed = u64::MAX;
        assert_eq!(set("water_quality", high, "test"), Err(SetError::Replaced));
        assert_eq!(state().as_ref().unwrap().opts[0].wanted, None);
        *state() = None;
        QUEUED.store(false, Ordering::Release);
        let _ = std::fs::remove_file(&path);
    }
}
