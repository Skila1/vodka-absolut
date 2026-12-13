//! A Windows shortcut beside `vodka.exe` that starts the launcher headless
//! (`vodka-launcher.exe --play`), for Playnite and other front-ends. The
//! shortcut holds no settings: `--play` reads the saved launcher config and
//! `settings.ini` at launch, exactly as the Play button does.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::{
    config::{self, Config},
    process,
};

/// The file name of the shortcut, created in the folder `vodka.exe` runs from.
pub const NAME: &str = "VODKA Play.lnk";

/// The argument that starts the launcher without a window and plays the game.
pub const PLAY_ARG: &str = "--play";

/// Where the shortcut belongs for this configuration: beside `vodka.exe`.
pub fn path(config: &Config) -> Result<PathBuf> {
    ensure!(
        !config::is_launcher_exe(&config.paths.larp_exe),
        "VODKA Executable is set to vodka-launcher.exe (the launcher itself). Select vodka.exe in Settings -> Game & Paths."
    );
    Ok(process::runtime_dir(&config.paths.larp_exe)?.join(NAME))
}

/// Creates or refreshes the shortcut beside `vodka.exe`, pointing at the
/// running launcher with `--play`. Returns the shortcut's path.
pub fn write(config: &Config) -> Result<PathBuf> {
    let target = path(config)?;
    let launcher = std::env::current_exe().context("Locating vodka-launcher.exe")?;
    let working_dir = launcher
        .parent()
        .context("The launcher needs a parent directory")?
        .to_owned();
    save_link(&target, &launcher, PLAY_ARG, &working_dir)
        .with_context(|| format!("Creating the shortcut {}", target.display()))?;
    Ok(target)
}

#[cfg(windows)]
fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Runs `body` on its own thread with COM initialized for that thread, so the
/// caller's apartment (Tauri's main or worker threads) is never touched.
#[cfg(windows)]
fn with_com<T: Send + 'static>(body: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    std::thread::spawn(move || {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .context("Initializing COM")?;
        let result = body();
        unsafe { CoUninitialize() };
        result
    })
    .join()
    .map_err(|_| anyhow::anyhow!("The shortcut writer stopped unexpectedly"))?
}

#[cfg(windows)]
fn save_link(link: &Path, target: &Path, args: &str, working_dir: &Path) -> Result<()> {
    use windows::{
        Win32::{
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile},
            UI::Shell::{IShellLinkW, ShellLink},
        },
        core::{Interface, PCWSTR},
    };

    let link = wide(link.as_os_str());
    let target = wide(target.as_os_str());
    let args = wide(args.as_ref());
    let working_dir = wide(working_dir.as_os_str());
    let description = wide("Start VODKA with the launcher's current settings".as_ref());
    with_com(move || unsafe {
        let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell.SetPath(PCWSTR(target.as_ptr()))?;
        shell.SetArguments(PCWSTR(args.as_ptr()))?;
        shell.SetWorkingDirectory(PCWSTR(working_dir.as_ptr()))?;
        shell.SetIconLocation(PCWSTR(target.as_ptr()), 0)?;
        shell.SetDescription(PCWSTR(description.as_ptr()))?;
        shell
            .cast::<IPersistFile>()?
            .Save(PCWSTR(link.as_ptr()), true)?;
        Ok(())
    })
}

#[cfg(not(windows))]
fn save_link(_link: &Path, _target: &Path, _args: &str, _working_dir: &Path) -> Result<()> {
    anyhow::bail!("Shortcuts are only supported on Windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_goes_beside_vodka_exe() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("vodka.exe");
        std::fs::write(&exe, b"").unwrap();
        let mut config = Config::default();
        config.paths.larp_exe = exe;
        assert_eq!(path(&config).unwrap(), temp.path().join(NAME));
    }

    #[test]
    fn shortcut_refuses_the_launcher_as_vodka_exe() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("vodka-launcher.exe");
        std::fs::write(&exe, b"").unwrap();
        let mut config = Config::default();
        config.paths.larp_exe = exe;
        assert!(path(&config).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn shortcut_round_trips_target_and_arguments() {
        use windows::{
            Win32::{
                System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ},
                UI::Shell::{IShellLinkW, ShellLink},
            },
            core::{Interface, PCWSTR},
        };

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("vodka-launcher.exe");
        std::fs::write(&target, b"").unwrap();
        let link = temp.path().join(NAME);
        save_link(&link, &target, PLAY_ARG, temp.path()).unwrap();
        assert!(link.is_file());

        let link_w = wide(link.as_os_str());
        let (path, args) = with_com(move || unsafe {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell
                .cast::<IPersistFile>()?
                .Load(PCWSTR(link_w.as_ptr()), STGM_READ)?;
            let mut path = [0u16; 1024];
            shell.GetPath(&mut path, std::ptr::null_mut(), 0)?;
            let mut args = [0u16; 1024];
            shell.GetArguments(&mut args)?;
            let text = |buf: &[u16]| {
                String::from_utf16_lossy(
                    &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())],
                )
            };
            Ok((text(&path), text(&args)))
        })
        .unwrap();
        assert!(
            Path::new(&path)
                .file_name()
                .unwrap()
                .eq_ignore_ascii_case("vodka-launcher.exe"),
            "{path}"
        );
        assert_eq!(args, PLAY_ARG);
    }
}
