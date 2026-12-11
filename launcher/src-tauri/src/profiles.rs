use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    config::{Config, SettingsProfile},
    settings::{self, Values},
};

#[derive(Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub(crate) enum Action {
    Create(String),
    Import(PathBuf),
    Rename(String),
    Select(String),
    Delete,
}

#[derive(Deserialize, Serialize)]
struct ProfileFile {
    name: String,
    #[serde(flatten)]
    profile: SettingsProfile,
}

fn available_name<'a>(config: &Config, name: &'a str) -> Result<&'a str> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 40,
        "Use a profile name of 1–40 characters."
    );
    ensure!(
        !name.eq_ignore_ascii_case("Default")
            && !std::iter::once(&config.active_profile)
                .chain(config.profiles.keys())
                .any(|existing| existing.eq_ignore_ascii_case(name)),
        "A profile with that name already exists."
    );
    Ok(name)
}

pub(crate) fn edit(base: &Path, mut config: Config, action: Action) -> Result<(Config, Values)> {
    let path = if config.paths.data_dir.as_os_str().is_empty() {
        None
    } else {
        Some(settings::path(&crate::config::data_dir(
            &config.paths.data_dir,
        )?))
    };
    let original = match &path {
        Some(path) => match fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
        },
        None => None,
    };
    let mut values = settings::parse(original.as_deref().unwrap_or_default());
    let switch = |config: &mut Config, name| {
        let outgoing = std::mem::replace(&mut config.active_profile, name);
        if outgoing != "Default" {
            config.profiles.insert(
                outgoing,
                SettingsProfile {
                    launch: config.launch.clone(),
                    settings: values.clone(),
                },
            );
        }
    };
    config.profiles.remove("Default");
    let selected = match action {
        Action::Import(path) => {
            let mut imported: ProfileFile = serde_json::from_str(
                &fs::read_to_string(&path)
                    .with_context(|| format!("Reading {}", path.display()))?,
            )
            .context("Invalid profile JSON")?;
            let name: String = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or(&imported.name)
                .trim()
                .chars()
                .take(40)
                .collect();
            ensure!(!name.is_empty(), "Use a profile name of 1–40 characters.");
            let name = if available_name(&config, &name).is_ok() {
                name
            } else {
                (2..)
                    .map(|index| {
                        let suffix = format!(" ({index})");
                        let prefix: String = name.chars().take(40 - suffix.len()).collect();
                        format!("{prefix}{suffix}")
                    })
                    .find(|candidate| available_name(&config, candidate).is_ok())
                    .expect("a free profile name")
            };
            // A shared profile must not select a DLL on this machine.
            imported.profile.launch.mfg_unlocker = config.launch.mfg_unlocker.clone();
            switch(&mut config, name);
            Some(imported.profile)
        }
        Action::Create(name) => {
            let name = available_name(&config, &name)?.to_owned();
            switch(&mut config, name);
            None
        }
        Action::Rename(name) => {
            ensure!(
                config.active_profile != "Default",
                "The Default profile cannot be renamed."
            );
            let name = name.trim();
            if !config.active_profile.eq_ignore_ascii_case(name) {
                available_name(&config, name)?;
            }
            config.active_profile = name.to_owned();
            None
        }
        Action::Select(name) => {
            let selected = if name == "Default" {
                SettingsProfile::default()
            } else {
                config
                    .profiles
                    .remove(&name)
                    .context("Profile not found.")?
            };
            switch(&mut config, name);
            Some(selected)
        }
        Action::Delete => {
            ensure!(
                config.active_profile != "Default",
                "The Default profile cannot be deleted."
            );
            config.active_profile = "Default".into();
            Some(SettingsProfile::default())
        }
    };
    if let Some(selected) = selected {
        config.launch = selected.launch;
        config.validate()?;
        let before = original.as_deref().unwrap_or_default();
        let after = settings::apply_profile(before, &selected.settings)?;
        if before != after {
            let Some(path) = &path else {
                bail!("Configure a Data Directory before loading these game settings.")
            };
            settings::atomic_write(path, after.as_bytes())?;
            if let Err(error) = config.save(base) {
                let restore = match &original {
                    Some(text) => settings::atomic_write(path, text.as_bytes()),
                    None => fs::remove_file(path).map_err(Into::into),
                };
                restore.with_context(|| {
                    format!("Could not save the profile ({error:#}) or restore settings.ini")
                })?;
                return Err(error);
            }
            return Ok((config, settings::parse(&after)));
        }
        values = settings::parse(&after);
    }
    config.save(base)?;
    Ok((config, values))
}

pub(crate) fn export(config: Config, path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")),
        "Choose a JSON file for the profile."
    );
    ensure!(
        !path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("launcher-config.json")),
        "Choose a different name from launcher-config.json."
    );
    let profile = if config.active_profile == "Default" {
        SettingsProfile::default()
    } else {
        let settings = if config.paths.data_dir.as_os_str().is_empty() {
            Values::new()
        } else {
            settings::load(&crate::config::data_dir(&config.paths.data_dir)?)?
        };
        SettingsProfile {
            launch: config.launch,
            settings,
        }
    };
    let mut json = serde_json::to_vec_pretty(&ProfileFile {
        name: config.active_profile,
        profile,
    })?;
    json.push(b'\n');
    settings::atomic_write(path, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_and_saves_profiles_without_touching_unmanaged_settings() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let mut config = Config::default();
        config.paths.data_dir = base.join("data");
        config.save(base).unwrap();
        let (mut config, _) = edit(base, config, Action::Create("Quality".into())).unwrap();
        config.launch.vsync = true;
        let path = settings::path(&config.paths.data_dir);
        settings::atomic_write(&path, b"[picture]\nupscaler = dlss\nframe_warp = on\ncustom = preserved\n").unwrap();

        let (config, values) = edit(base, config, Action::Select("Default".into())).unwrap();
        assert!(!config.launch.vsync);
        assert!(values.is_empty());
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("custom = preserved"));
        assert!(contents.contains("frame_warp = on"));
        let (config, values) = edit(
            base,
            Config::load(base).unwrap(),
            Action::Select("Quality".into()),
        )
        .unwrap();
        assert!(config.launch.vsync);
        assert_eq!(values["upscaler"], "dlss");
        let (config, _) = edit(base, config, Action::Rename("High quality".into())).unwrap();
        assert_eq!(config.active_profile, "High quality");
        let (config, values) = edit(base, config, Action::Delete).unwrap();
        assert_eq!(config.active_profile, "Default");
        assert!(values.is_empty());
        assert!(edit(base, config, Action::Delete).is_err());
    }

    #[test]
    fn copying_a_profile_preserves_edits_and_selecting_default_uses_vodka_defaults() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let mut config = Config::default();
        config.paths.data_dir = base.join("data");
        config.launch.vsync = true;
        settings::atomic_write(
            &settings::path(&config.paths.data_dir),
            b"[picture]\nframe_rate = 60\n",
        )
        .unwrap();
        let (config, values) = edit(base, config, Action::Create("Copy".into())).unwrap();
        assert!(config.launch.vsync);
        assert_eq!(values["frame_rate"], "60");
        let (config, values) = edit(base, config, Action::Select("Default".into())).unwrap();
        assert_eq!(config.launch, crate::config::LaunchOptions::default());
        assert!(values.is_empty());
        assert!(config.profiles["Copy"].launch.vsync);
        assert!(!config.profiles.contains_key("Default"));
    }

    #[test]
    fn exports_default_without_a_configured_data_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("Default.json");
        export(Config::default(), &path).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(file["name"], "Default");
        assert_eq!(
            file["launch"],
            serde_json::to_value(crate::config::LaunchOptions::default()).unwrap()
        );
        assert_eq!(file["settings"], serde_json::json!({}));
        let path = root.path().join("Default.json");
        let (config, values) = edit(root.path(), Config::default(), Action::Import(path)).unwrap();
        assert_eq!(config.active_profile, "Default (2)");
        assert_eq!(config.launch, Default::default());
        assert!(values.is_empty());
    }

    #[test]
    fn round_trips_custom_profiles_without_overwriting_existing_profiles() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let mut config = Config::default();
        config.paths.data_dir = base.join("data");
        let (mut config, _) = edit(base, config, Action::Create("Quality".into())).unwrap();
        config.launch.vsync = true;
        settings::atomic_write(
            &settings::path(&config.paths.data_dir),
            b"[picture]\nframe_rate = 60\n",
        )
        .unwrap();
        let destination = base.join("Quality.json");
        export(config.clone(), &destination).unwrap();
        let exported: serde_json::Value =
            serde_json::from_slice(&fs::read(&destination).unwrap()).unwrap();
        assert_eq!(exported["name"], "Quality");
        assert_eq!(exported["launch"]["vsync"], true);
        assert_eq!(exported["settings"]["frame_rate"], "60");
        assert!(exported.get("paths").is_none());

        let (loaded, values) = edit(base, config, Action::Import(destination)).unwrap();
        assert_eq!(loaded.active_profile, "Quality (2)");
        assert!(loaded.launch.vsync);
        assert_eq!(values["frame_rate"], "60");
        assert!(loaded.profiles.contains_key("Quality"));
        assert_eq!(Config::load(base).unwrap(), loaded);

        let renamed = base.join("Performance.json");
        export(loaded.clone(), &renamed).unwrap();
        let (loaded, _) = edit(base, loaded, Action::Import(renamed)).unwrap();
        assert_eq!(loaded.active_profile, "Performance");

        let invalid = base.join("Invalid.json");
        fs::write(
            &invalid,
            r#"{"name":"Invalid","launch":{},"settings":{"frame_rate":"invalid"}}"#,
        )
        .unwrap();
        assert!(edit(base, loaded.clone(), Action::Import(invalid)).is_err());
        assert_eq!(Config::load(base).unwrap(), loaded);
        assert_eq!(
            settings::load(&loaded.paths.data_dir).unwrap()["frame_rate"],
            "60"
        );
    }

    #[test]
    fn restores_the_ini_when_saving_the_selection_fails() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.data_dir = root.path().join("data");
        let path = settings::path(&config.paths.data_dir);
        let original = b"[picture]\nupscaler = dlss\n";
        settings::atomic_write(&path, original).unwrap();
        let (config, _) = edit(root.path(), config, Action::Create("New".into())).unwrap();
        let bad_base = root.path().join("launcher-config.json");
        assert!(edit(&bad_base, config, Action::Select("Default".into())).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
