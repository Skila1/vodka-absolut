use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::settings::{self, DEFAULT, SETTINGS};

pub const GAME_EXE: &str = "game_scarlett_master.exe";
pub const THEME_TOKENS: &[&str] = &[
    "bg",
    "bg-elevated",
    "surface",
    "surface-hover",
    "border",
    "border-strong",
    "fg",
    "fg-muted",
    "fg-subtle",
    "accent",
    "accent-fg",
    "ok",
    "warn",
    "danger",
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Paths {
    pub game_dir: PathBuf,
    pub larp_exe: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub bindings: PathBuf,
    pub shader_replace: PathBuf,
    /// Extra mods folder (`LARP_MODS_DIR`), searched before `mods` beside vodka.exe.
    pub mods_dir: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayStationInput {
    #[default]
    Auto,
    Native,
    Sdl,
}

// Read the old checkbox only when the new selection is absent. A serde
// alias would reject configs containing both keys as a duplicate field.
mod ds_input {
    use super::PlayStationInput;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PlayStationInput, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SavedInput {
            ds_input: Option<PlayStationInput>,
            #[serde(default)]
            ds_prefer_native: bool,
        }
        let saved = SavedInput::deserialize(deserializer)?;
        Ok(saved.ds_input.unwrap_or(if saved.ds_prefer_native {
            PlayStationInput::Native
        } else {
            PlayStationInput::Auto
        }))
    }

    pub fn serialize<S: Serializer>(mode: &PlayStationInput, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("dsInput", mode)])
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LaunchOptions {
    pub console: String,
    pub resolution: String,
    pub skip_intro: bool,
    pub stream_budget: Option<u64>,
    pub card_budget: Option<u64>,
    pub kept_mips_mb: Option<u64>,
    pub ultimate_edition: bool,
    pub vice_city_pack: bool,
    pub dlss_preset: String,
    pub dlss_int8: String,
    pub rt: String,
    pub mip_bias: Option<f32>,
    pub subrender_workers: u8,
    pub lazy_pipelines: bool,
    pub prepare_mode: String,
    pub perf_overlay: bool,
    pub hide_pipeline_banner: bool,
    pub auto_minimize: bool,
    pub game_language: String,
    pub ultrawide: bool,
    pub disable_native_mods: bool,
    pub allow_tearing: bool,
    pub vsync: bool,
    pub hdr_max_nits: Option<u64>,
    pub hdr_paper_white: Option<u64>,
    pub async_compute: bool,
    pub weather_fix: bool,
    pub gpu_crash_diagnostics: bool,
    #[serde(flatten, with = "ds_input")]
    pub ds_input: PlayStationInput,
    pub ds_triggers: bool,
    pub ds_trigger_strength: String,
    /// The touchpad's speed on the map, in percent (`LARP_DS_TOUCHPAD_MAP_SPEED` / 100).
    pub ds_touchpad_map_speed: Option<u32>,
    pub ds_lightbar: String,
    pub ds_haptics: bool,
    pub xbox_triggers: String,
    pub ds_gyro: bool,
    pub ds_gyro_x: Option<i64>,
    pub ds_gyro_y: Option<i64>,
    pub ds_gyro_invert_y: bool,
    pub ds_gyro_smoothing: String,
    pub dstorage_cache_gb: Option<u64>,
    pub use_mfg_unlocker: bool,
    pub mfg_unlocker: PathBuf,
    /// A `VODKA Play.lnk` was created beside vodka.exe; keep it current on save.
    pub play_shortcut: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            console: "series-s".into(),
            resolution: DEFAULT.into(),
            skip_intro: true,
            stream_budget: None,
            card_budget: None,
            kept_mips_mb: None,
            ultimate_edition: false,
            vice_city_pack: false,
            dlss_preset: DEFAULT.into(),
            dlss_int8: "off".into(),
            rt: "hardware".into(),
            mip_bias: None,
            subrender_workers: 8,
            lazy_pipelines: false,
            prepare_mode: "full".into(),
            perf_overlay: false,
            hide_pipeline_banner: false,
            auto_minimize: true,
            game_language: "auto".into(),
            ultrawide: false,
            disable_native_mods: false,
            allow_tearing: true,
            vsync: false,
            hdr_max_nits: None,
            hdr_paper_white: None,
            async_compute: true,
            weather_fix: false,
            gpu_crash_diagnostics: false,
            ds_input: PlayStationInput::Auto,
            ds_triggers: true,
            ds_trigger_strength: "strong".into(),
            ds_touchpad_map_speed: None,
            ds_lightbar: "dynamic".into(),
            ds_haptics: true,
            xbox_triggers: "off".into(),
            ds_gyro: false,
            ds_gyro_x: Some(100),
            ds_gyro_y: Some(100),
            ds_gyro_invert_y: false,
            ds_gyro_smoothing: "low".into(),
            dstorage_cache_gb: None,
            use_mfg_unlocker: true,
            mfg_unlocker: PathBuf::new(),
            play_shortcut: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Theme {
    pub preset: String,
    pub colors: settings::Values,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            preset: "ember".into(),
            colors: Default::default(),
        }
    }
}

/// Use the Windows display language, which may differ from the regional format.
pub fn system_language() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        let mut name = [0u16; 85];
        // SAFETY: the default sort ID is zero. The binding supplies the buffer length.
        let n = unsafe { LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut name), 0) };
        if n > 1 {
            return String::from_utf16(&name[..n as usize - 1]).ok();
        }
    }
    None
}

fn default_language() -> String {
    "auto".into()
}

/// The engine's ranges for `LARP_HDR_MAX_NITS` and `LARP_HDR_PAPER_WHITE`
/// (`larp_gpu::hdr`), which it clamps to.
pub const HDR_MAX_NITS: std::ops::RangeInclusive<u64> = 200..=10_000;
pub const HDR_PAPER_WHITE: std::ops::RangeInclusive<u64> = 80..=500;

pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "auto", "ar", "en", "zh-CN", "zh-TW", "es", "pt-BR", "fr", "de", "ru", "it", "pl", "tr", "ko",
];

pub const SUPPORTED_GAME_LANGUAGES: &[&str] = &[
    "auto", "en-US", "fr-FR", "de-DE", "it-IT", "es-ES", "es-MX", "pt-BR", "pt-PT", "ru-RU",
    "pl-PL", "ko-KR", "zh-CN", "zh-TW",
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SettingsProfile {
    pub launch: LaunchOptions,
    pub settings: settings::Values,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Config {
    pub paths: Paths,
    pub launch: LaunchOptions,
    #[serde(default)]
    pub active_profile: String,
    pub profiles: BTreeMap<String, SettingsProfile>,
    pub theme: Theme,
    #[serde(default = "default_language")]
    pub language: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            paths: Paths::default(),
            launch: LaunchOptions::default(),
            active_profile: "Default".into(),
            profiles: BTreeMap::new(),
            theme: Theme::default(),
            language: default_language(),
        }
    }
}

impl Config {
    pub fn initial(base: &Path) -> Self {
        let from_env = |key| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let cwd = env::current_dir().ok();
        let launcher = env::current_exe().ok();
        let beside = launcher.as_deref().and_then(Path::parent);
        let game_dir = from_env("LARP_GAME_DIR")
            .or_else(|| {
                [cwd.as_deref(), beside, beside.and_then(Path::parent)]
                    .into_iter()
                    .flatten()
                    .find(|dir| dir.join(GAME_EXE).is_file())
                    .map(Path::to_owned)
            })
            .unwrap_or_default();
        let larp_exe = [beside, cwd.as_deref(), Some(game_dir.as_path())]
            .into_iter()
            .flatten()
            .filter(|dir| !dir.as_os_str().is_empty())
            .flat_map(|dir| {
                [
                    dir.join("vodka.exe"),
                    dir.join("bin").join("vodka.exe"),
                    dir.join("larp.exe"),
                    dir.join("bin").join("larp.exe"),
                ]
            })
            .find(|file| file.is_file())
            .unwrap_or_default();
        let bindings = from_env("LARP_MNK_BINDINGS").unwrap_or_else(|| {
            let file = game_dir.join("bindings.ini");
            if file.is_absolute() && file.is_file() {
                file
            } else {
                PathBuf::new()
            }
        });
        let data_dir = from_env("LARP_DATA_DIR")
            .or_else(|| existing_subdir(&game_dir, "data"))
            .or_else(|| beside.and_then(|dir| existing_subdir(dir, "data")))
            .unwrap_or_else(|| base.join("data"));
        // A portable install keeps its cache beside the launcher (#709).
        let cache_dir = from_env("LARP_CACHE_DIR")
            .or_else(|| beside.and_then(|dir| existing_subdir(dir, "cache")))
            .unwrap_or_else(|| base.join("cache"));
        let mut config = Self {
            paths: Paths {
                game_dir,
                larp_exe,
                data_dir,
                bindings,
                cache_dir,
                shader_replace: from_env("LARP_SHADER_REPLACE").unwrap_or_default(),
                mods_dir: PathBuf::new(),
            },
            active_profile: String::new(),
            ..Self::default()
        };
        config.migrate_profiles();
        config
    }

    fn next_profile_name(&self) -> String {
        (1..).map(|index| format!("Profile {index}"))
            .find(|name| !std::iter::once(&self.active_profile).chain(self.profiles.keys())
                .any(|existing| existing.eq_ignore_ascii_case(name)))
            .expect("a free profile name")
    }

    fn migrate_profiles(&mut self) -> bool {
        let mut removed_default = false;
        if let Some(profile) = self.profiles.remove("Default") {
            removed_default = true;
            if profile != SettingsProfile::default() {
                self.profiles.insert(self.next_profile_name(), profile);
            }
        }
        if !self.active_profile.is_empty() && self.active_profile != "Default" {
            return removed_default;
        }
        let settings_path = settings::path(&self.paths.data_dir);
        let existing_settings = !self.paths.data_dir.as_os_str().is_empty()
            && settings_path.is_file()
            && settings::load(&self.paths.data_dir).map_or(true, |values| !values.is_empty());
        if self.launch != LaunchOptions::default() || existing_settings {
            self.active_profile = self.next_profile_name();
            return true;
        }
        if self.active_profile.is_empty() {
            self.active_profile = "Default".into();
            return true;
        }
        removed_default
    }

    pub fn load(base: &Path) -> Result<Self> {
        let path = base.join("launcher-config.json");
        match fs::read(&path) {
            Ok(bytes) => {
                // serde_json rejects a UTF-8 byte order mark, which Windows editors add.
                let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
                let mut config: Self = serde_json::from_slice(json)
                    .with_context(|| format!("Reading {}", path.display()))?;
                let beside = env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(Path::to_owned));
                let mut dirty = migrate_core_exe(&mut config.paths, beside.as_deref());
                let clamped = config.launch.subrender_workers.clamp(5, 8);
                if clamped != config.launch.subrender_workers {
                    config.launch.subrender_workers = clamped;
                    dirty = true;
                }
                if config.launch.rt != "hardware" {
                    config.launch.rt = "hardware".into();
                    dirty = true;
                }
                if !SUPPORTED_LANGUAGES.contains(&config.language.as_str()) {
                    config.language = default_language();
                    dirty = true;
                }
                if !SUPPORTED_GAME_LANGUAGES.contains(&config.launch.game_language.as_str()) {
                    config.launch.game_language = "auto".into();
                    dirty = true;
                }
                if config.migrate_profiles() || dirty {
                    let _ = config.save(base);
                }
                Ok(config)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::initial(base)),
            Err(error) => Err(error).with_context(|| format!("Opening {}", path.display())),
        }
    }

    pub fn save(&self, base: &Path) -> Result<()> {
        self.validate()?;
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        settings::atomic_write(&base.join("launcher-config.json"), &bytes)
    }

    pub fn validate(&self) -> Result<()> {
        let options = &self.launch;
        ensure!(
            [options.ds_gyro_x, options.ds_gyro_y].into_iter().flatten().all(|v| (1..=300).contains(&v)),
            "Choose gyro sensitivity between 1% and 300%"
        );
        ensure!(
            matches!(options.ds_gyro_smoothing.as_str(), "off" | "low" | "medium" | "high"),
            "Choose a gyro smoothing level"
        );
        ensure!(
            matches!(options.console.as_str(), "series-x" | "series-s"),
            "Choose a console"
        );
        ensure!(
            options.resolution == DEFAULT
                || SETTINGS.iter().any(|def| {
                    def.key == "resolution"
                        && def
                            .choices
                            .iter()
                            .any(|choice| choice.text == options.resolution)
                }),
            "Choose a supported resolution"
        );
        ensure!(
            matches!(
                options.dlss_preset.as_str(),
                "default" | "M" | "L" | "K" | "J" | "E" | "D" | "C" | "B" | "A"
            ),
            "Choose a supported DLSS preset"
        );
        ensure!(
            matches!(
                options.dlss_int8.as_str(),
                "off"
                    | "auto-precision"
                    | "auto-performance"
                    | "m-int8"
                    | "m-perf"
                    | "l-int8"
                    | "l-perf"
            ),
            "Choose a supported DLSS INT8 mode"
        );
        ensure!(
            matches!(options.rt.as_str(), "hardware" | "off"),
            "Choose a ray tracing mode"
        );
        ensure!(
            SUPPORTED_LANGUAGES.contains(&self.language.as_str()),
            "Choose a supported launcher language"
        );
        ensure!(
            SUPPORTED_GAME_LANGUAGES.contains(&options.game_language.as_str()),
            "Choose a supported game language"
        );
        ensure!(
            options.mip_bias.is_none_or(f32::is_finite),
            "Mip bias must be a finite number"
        );
        ensure!(
            matches!(options.prepare_mode.as_str(), "full" | "balanced" | "fast"),
            "Choose a supported shader preparation mode"
        );
        ensure!(
            (5..=8).contains(&options.subrender_workers),
            "Subrender workers must be between 5 and 8"
        );
        ensure!(
            options
                .ds_touchpad_map_speed
                .is_none_or(|percent| (25..=300).contains(&percent)),
            "Touchpad Map Speed must be between 25 and 300 %"
        );
        for (label, value) in [
            ("Stream budget", options.stream_budget),
            ("Card budget", options.card_budget),
        ] {
            ensure!(
                value.is_none_or(|amount| (1..=(u64::MAX >> 20)).contains(&amount)),
                "{label} must be a positive number of MB"
            );
        }
        for (label, value, range) in [
            ("HDR peak brightness", options.hdr_max_nits, HDR_MAX_NITS),
            ("HDR paper white", options.hdr_paper_white, HDR_PAPER_WHITE),
        ] {
            ensure!(
                value.is_none_or(|nits| range.contains(&nits)),
                "{label} must be between {} and {} nits",
                range.start(),
                range.end()
            );
        }
        ensure!(
            options
                .dstorage_cache_gb
                .is_none_or(|amount| amount <= (u64::MAX >> 30)),
            "DirectStorage cache cap is too large"
        );
        ensure!(
            matches!(
                self.theme.preset.as_str(),
                "ember" | "obsidian" | "paper" | "zinc" | "chalk"
            ),
            "Unknown theme"
        );
        for (key, value) in &self.theme.colors {
            let digits = value.strip_prefix('#').unwrap_or("");
            ensure!(
                THEME_TOKENS.contains(&key.as_str())
                    && digits.len() == 6
                    && digits.bytes().all(|digit| digit.is_ascii_hexdigit()),
                "Invalid theme color {key}"
            );
        }
        Ok(())
    }
}

pub fn absolute(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "Choose an absolute path");
    // Keep the user-facing Windows path syntax for arguments and environment variables.
    Ok(path.to_owned())
}

fn is_in_source_tree(path: &Path) -> bool {
    path.ancestors().any(|dir| dir.join(".larp-root").is_file())
}

pub fn writable_dir(path: &Path) -> Result<PathBuf> {
    let path = absolute(path)?;
    let parent = path
        .ancestors()
        .find(|dir| dir.exists())
        .context("This drive does not exist")?;
    let resolved = parent.canonicalize()?;
    ensure!(resolved.is_dir(), "{} is a file", parent.display());
    ensure!(
        !is_in_source_tree(&resolved),
        "Choose a folder outside the LARP source tree"
    );
    Ok(path)
}

/// `<dir>/<name>` when `dir` is absolute and already holds that folder:
/// the `data` and `cache` folders of a packaged or portable install.
fn existing_subdir(dir: &Path, name: &str) -> Option<PathBuf> {
    let sub = dir.join(name);
    (sub.is_absolute() && sub.is_dir()).then_some(sub)
}

pub fn data_dir(path: &Path) -> Result<PathBuf> {
    let dir = writable_dir(path)?;
    writable_dir(&dir.join("7952987A"))?;
    Ok(dir)
}

/// A custom runner may have any name, including in the title directory.
/// Check both the saved name and the file it points at before launching (#1456).
pub fn validate_runner_target(path: &Path) -> Result<()> {
    let resolved = path.canonicalize().ok();
    check_runner_names(path, resolved.as_deref())
}

fn check_runner_names(path: &Path, resolved: Option<&Path>) -> Result<()> {
    const LAUNCHER: &str =
        "That is the launcher itself (vodka-launcher.exe). Select vodka.exe instead.";
    for candidate in std::iter::once(path).chain(resolved) {
        if let Some(name) = candidate.file_name() {
            ensure!(
                !name.eq_ignore_ascii_case(GAME_EXE),
                "Select the VODKA executable (vodka.exe)"
            );
            ensure!(
                !name.eq_ignore_ascii_case("vodka-launcher.exe")
                    && !name.eq_ignore_ascii_case("larp-launcher.exe"),
                LAUNCHER
            );
        }
    }
    if let Some(given) = resolved
        && let Ok(current) = env::current_exe().and_then(|p| p.canonicalize())
    {
        ensure!(given != current, LAUNCHER);
    }
    Ok(())
}

pub fn validate_path(key: &str, path: &Path) -> Result<()> {
    match key {
        "gameDir" => {
            ensure!(
                absolute(path)?.join(GAME_EXE).is_file(),
                "Select the folder containing {GAME_EXE}"
            );
        }
        "larpExe" => {
            ensure!(
                absolute(path)?.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
                "Select the VODKA executable (vodka.exe)"
            );
            validate_runner_target(path)?;
        }
        "dataDir" => {
            data_dir(path)?;
        }
        "cacheDir" => {
            writable_dir(path)?;
        }
        "modsDir" => {
            ensure!(
                path.as_os_str().is_empty() || absolute(path)?.is_dir(),
                "Select a mods folder"
            );
        }
        "shaderReplace" => {
            ensure!(
                path.as_os_str().is_empty() || absolute(path)?.is_dir(),
                "Select a shader replacement folder"
            );
        }
        "bindings" | "mfgUnlocker" => {
            let ext = if key == "bindings" { "ini" } else { "dll" };
            ensure!(
                path.as_os_str().is_empty()
                    || (absolute(path)?.is_file()
                        && path
                            .extension()
                            .is_some_and(|given| given.eq_ignore_ascii_case(ext))),
                "Select an existing .{ext} file"
            );
        }
        _ => anyhow::bail!("Unknown path field"),
    }
    Ok(())
}

pub fn migrate_core_exe(paths: &mut Paths, beside: Option<&Path>) -> bool {
    let is_legacy_name = paths
        .larp_exe
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("larp.exe"));
    if is_legacy_name
        && let Some(parent) = paths.larp_exe.parent()
    {
        let sibling = parent.join("vodka.exe");
        if sibling.is_file() {
            paths.larp_exe = sibling;
            return true;
        }
    }
    if (paths.larp_exe.as_os_str().is_empty() || !paths.larp_exe.is_file())
        && let Some(dir) = beside
    {
        let beside_vodka = dir.join("vodka.exe");
        if beside_vodka.is_file() {
            paths.larp_exe = beside_vodka;
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gyro_defaults_and_validation() {
        let mut config: Config = serde_json::from_str(r#"{"launch":{"dsHaptics":true}}"#).unwrap();
        assert!(!config.launch.ds_gyro);
        assert_eq!(config.launch.ds_gyro_x, Some(100));
        assert_eq!(config.launch.ds_gyro_smoothing, "low");
        config.launch.ds_gyro = true;
        config.launch.ds_gyro_x = None;
        config.validate().unwrap();
        let json = serde_json::to_value(&config).unwrap();
        assert_eq!(json["launch"]["dsGyro"], true);
        config.launch.ds_gyro_y = Some(301);
        assert!(config.validate().is_err());
        config.launch.ds_gyro_y = Some(1);
        config.launch.ds_gyro_smoothing = "unknown".into();
        assert!(config.validate().is_err());
    }


    #[test]
    fn runner_check_uses_both_selected_and_resolved_names() {
        let alias = Path::new("custom-runner.exe");
        let game = Path::new(GAME_EXE);
        let launcher = Path::new("VODKA-Launcher.exe");
        assert!(check_runner_names(alias, Some(game)).is_err());
        assert!(check_runner_names(game, Some(alias)).is_err());
        assert!(check_runner_names(alias, Some(launcher)).is_err());
        assert!(check_runner_names(launcher, None).is_err());
        assert!(check_runner_names(alias, Some(Path::new("vodka.exe"))).is_ok());
    }

    #[test]
    fn playstation_input_migrates_the_checkbox_and_round_trips_one_choice() {
        use PlayStationInput::{Auto, Native, Sdl};
        for (json, expected) in [
            (r#"{}"#, Auto),
            (r#"{"launch":{}}"#, Auto),
            (r#"{"launch":{"dsPreferNative":false}}"#, Auto),
            (r#"{"launch":{"dsPreferNative":true}}"#, Native),
            (r#"{"launch":{"dsPreferNative":true,"dsInput":"sdl"}}"#, Sdl),
            (r#"{"launch":{"dsInput":"auto","dsPreferNative":true}}"#, Auto),
        ] {
            let config: Config = serde_json::from_str(json).unwrap();
            assert_eq!(config.launch.ds_input, expected);
        }
        let mut config = Config::default();
        config.launch.ds_triggers = false;
        config.launch.ds_haptics = false;
        config.launch.ds_trigger_strength = "weak".into();
        config.launch.ds_lightbar = "amber".into();
        for (mode, value) in [(Native, "native"), (Sdl, "sdl"), (Auto, "auto")] {
            config.launch.ds_input = mode;
            config.validate().unwrap();
            let saved = serde_json::to_value(&config).unwrap();
            assert_eq!(saved["launch"]["dsInput"], value);
            assert!(saved["launch"].get("dsPreferNative").is_none());
            assert_eq!(serde_json::from_value::<Config>(saved).unwrap(), config);
        }
    }

    #[test]
    fn old_configs_keep_full_preparation_and_modes_round_trip() {
        let mut config: Config = serde_json::from_str(r#"{"launch": {"lazyPipelines": true}}"#).unwrap();
        assert_eq!(config.launch.prepare_mode, "full");
        for mode in ["fast", "balanced", "full"] {
            config.launch.prepare_mode = mode.into();
            config.validate().unwrap();
            let saved = serde_json::to_value(&config).unwrap();
            assert_eq!(saved["launch"]["prepareMode"], mode);
            let restored = serde_json::from_value::<Config>(saved).unwrap();
            assert_eq!(restored.launch.prepare_mode, mode);
            assert!(restored.launch.lazy_pipelines);
        }
        config.launch.prepare_mode = "unsupported".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn seeds_default_for_new_users_and_preserves_legacy_settings_in_profile_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Config::load(dir.path()).unwrap().active_profile, "Default");
        let data = dir.path().join("data");
        let path = settings::path(&data);
        settings::atomic_write(&path, b"[picture]\nupscaler = dlss\n").unwrap();
        let legacy = serde_json::json!({ "paths": { "dataDir": data }, "launch": { "vsync": true } });
        fs::write(dir.path().join("launcher-config.json"), legacy.to_string()).unwrap();

        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.active_profile, "Profile 1");
        assert!(loaded.launch.vsync);
        assert!(!loaded.profiles.contains_key("Default"));
        assert_eq!(settings::load(&data).unwrap()["upscaler"], "dlss");
        assert_eq!(Config::load(dir.path()).unwrap(), loaded);
    }

    #[test]
    fn dlss_int8_defaults_to_off_and_validates_modes() {
        let mut config: Config =
            serde_json::from_str(r#"{"launch": {"dlssPreset": "K"}}"#).unwrap();
        assert_eq!(config.launch.dlss_int8, "off");
        for mode in [
            "off",
            "auto-precision",
            "auto-performance",
            "m-int8",
            "m-perf",
            "l-int8",
            "l-perf",
        ] {
            config.launch.dlss_int8 = mode.into();
            config.validate().unwrap();
        }
        config.launch.dlss_int8 = "unsupported".into();
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "Choose a supported DLSS INT8 mode"
        );
    }

    #[test]
    fn launcher_language_follows_windows_unless_explicitly_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher-config.json");
        for (json, expected) in [
            ("{}", "auto"),
            (r#"{"language":"en"}"#, "en"),
            (r#"{"language":"ar"}"#, "ar"),
            (r#"{"language":"unknown"}"#, "auto"),
        ] {
            fs::write(&path, json).unwrap();
            let config = Config::load(dir.path()).unwrap();
            assert_eq!(config.language, expected);
            assert_eq!(config.launch.game_language, "auto");
            config.validate().unwrap();
        }
    }

    #[test]
    fn loads_a_config_saved_with_a_utf8_bom() {
        // Windows PowerShell and older Notepad write UTF-8 with a byte order mark.
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            "\u{feff}{\"language\":\"de\",\"launch\":{\"console\":\"series-x\"}}",
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.language, "de");
        assert_eq!(loaded.launch.console, "series-x");
    }

    #[test]
    fn hdr_brightness_is_unset_by_default_and_kept_in_the_engine_range() {
        let mut config: Config = serde_json::from_str(r#"{"launch": {}}"#).unwrap();
        assert_eq!(config.launch.hdr_max_nits, None);
        assert_eq!(config.launch.hdr_paper_white, None);
        config.launch.hdr_max_nits = Some(1000);
        config.launch.hdr_paper_white = Some(200);
        config.validate().unwrap();
        config.launch.hdr_paper_white = Some(50);
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "HDR paper white must be between 80 and 500 nits"
        );
        config.launch.hdr_paper_white = None;
        config.launch.hdr_max_nits = Some(20_000);
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "HDR peak brightness must be between 200 and 10000 nits"
        );
    }

    #[test]
    fn migrates_legacy_rt_off_to_hardware() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("launcher-config.json"),
            r#"{"launch": {"rt": "off"}}"#,
        )
        .unwrap();
        let loaded = Config::load(dir.path()).unwrap();
        assert_eq!(loaded.launch.rt, "hardware");
    }

    #[test]
    fn migrates_legacy_larp_exe_to_vodka_exe() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("larp.exe");
        let vodka = dir.path().join("vodka.exe");
        fs::write(&legacy, b"old").unwrap();
        fs::write(&vodka, b"new").unwrap();
        let mut paths = Paths {
            larp_exe: legacy,
            ..Paths::default()
        };
        assert!(migrate_core_exe(&mut paths, None));
        assert_eq!(paths.larp_exe, vodka);
    }

    #[test]
    fn touchpad_map_speed_is_unset_in_old_configs_and_keeps_its_range() {
        let mut config: Config = serde_json::from_str(r#"{"launch": {"dsTriggers": true}}"#).unwrap();
        assert_eq!(config.launch.ds_touchpad_map_speed, None);
        for (speed, fits) in [(24, false), (25, true), (100, true), (300, true), (301, false)] {
            config.launch.ds_touchpad_map_speed = Some(speed);
            assert_eq!(config.validate().is_ok(), fits, "{speed}");
        }
        // The name types.ts uses.
        config.launch.ds_touchpad_map_speed = Some(150);
        let saved = serde_json::to_value(&config.launch).unwrap();
        assert_eq!(saved["dsTouchpadMapSpeed"], 150);
    }

    #[test]
    fn config_round_trips_paths_launch_and_palette() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::initial(dir.path());
        config.active_profile = "Profile 1".into();
        config.launch.resolution = "2560x1440".into();
        config.launch.card_budget = Some(6144);
        config.theme.preset = "paper".into();
        config
            .theme
            .colors
            .insert("accent".into(), "#333333".into());
        config.save(dir.path()).unwrap();
        assert_eq!(Config::load(dir.path()).unwrap(), config);
        config
            .theme
            .colors
            .insert("accent".into(), "#xyzxyz".into());
        assert!(config.save(dir.path()).is_err());
        assert_eq!(
            Config::load(dir.path()).unwrap().theme.colors["accent"],
            "#333333"
        );
    }

    #[test]
    fn existing_subdir_finds_portable_folders_only_when_present() {
        let install = tempfile::tempdir().unwrap();
        fs::create_dir(install.path().join("cache")).unwrap();
        fs::write(install.path().join("data"), b"").unwrap();

        assert_eq!(
            existing_subdir(install.path(), "cache"),
            Some(install.path().join("cache"))
        );
        assert_eq!(
            existing_subdir(install.path(), "data"),
            None,
            "a file is not a folder"
        );
        assert_eq!(existing_subdir(install.path(), "missing"), None);
        assert_eq!(
            existing_subdir(Path::new(""), "src"),
            None,
            "an unset directory never resolves against the working directory"
        );
    }
}
