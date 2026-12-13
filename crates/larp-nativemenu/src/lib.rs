//! The layer's settings as a tab of the title's own settings menu (pause
//! menu, Settings), with `LARP_NATIVE_MENU=1`: one place for every setting,
//! moved through with the title's own navigation, look and prompts.
//!
//! The tab (heading "VODKA") has a section per page of the F10 menu,
//! Picture and Untested, and a row per option F10 lists (`plan`): a switch
//! for an on/off option, a slider for a scale of numbers, a stepper for the
//! rest, whose entries are `default` and the option's choices by name. A row
//! shows the file's value; a change made on it goes the way of an F10
//! change (`larp_hle::settings::set`: the file at once, the title at once
//! or, for an option that takes effect at the next start, then), and a
//! change made elsewhere (F10, F7) shows on the row while the menu is open.
//! A change the title's own rows commit to a field the file sets is kept
//! as the file's (`larp_hle::settings::adopt_title_changes`); a change of
//! ours made while the menu is open goes into the menu's own copies of the
//! settings block too, so its close neither asks to save it nor puts an
//! older value back.
//!
//! How (the title's menu, build 1.0.2.1, `larp_game::hooks::SettingsMenu`):
//! the text lookup is detoured to answer our keys where the title has no
//! text; the tab list's build, to add our tab through the title's own add
//! after its tabs; the finish of a tab's sections, to put our rows into our
//! tab's sections before the title counts them; the open menu's update, to
//! push values changed elsewhere; the RESTORE DEFAULT and RESTORE ALL
//! prompts' handlers, as a guard that keeps the title's restore from ever
//! touching a row of ours (it would restore a setting node our rows do not
//! have: a fault). On our tab those prompts are dim and their key does
//! nothing (our rows report `CanRestoreDefault` 0), so the guard is not
//! reached there; F10, or a stepper's first entry, sets an option back to
//! `default`. Rows are objects of ours laid out as the
//! title's row classes, with copies of their vtables in which the slots
//! that read and keep a setting, release the row and listen to its changes
//! are ours (`hooks`). Nothing is used before the table is compared with
//! the image (`image::check`); one difference leaves the menu as it is,
//! with one log line.
//!
//! Ported from the contributor's own C++ settings-menu rows for the same
//! build; contributed under this tree's licence.

mod apply;
mod hooks;
mod image;
mod plan;
mod rows;
mod text;

use std::sync::atomic::{AtomicUsize, Ordering};

use larp_game::hooks::Function;

/// Whether `LARP_NATIVE_MENU=1` asks for the tab.
pub fn enabled() -> bool {
    std::env::var("LARP_NATIVE_MENU").is_ok_and(|v| v.trim() == "1")
}

/// Places the tab's hooks in the image at `base`, if `LARP_NATIVE_MENU=1`
/// and it is a build we have the table for, unchanged where the table says.
/// Call before the title runs, after the settings are loaded and the
/// settings manager is hooked (`apps/larp` `hooks::settings`).
pub fn install(blake3_hex: &str, base: usize) {
    if !enabled() {
        return;
    }
    let Some(t) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.settings_menu.as_ref()) else {
        tracing::warn!("native menu: off: no table of the title's settings menu for this build");
        return;
    };
    if let Err(why) = image::check(t, base, &image::Live { base }) {
        tracing::warn!("native menu: off: {why}");
        return;
    }
    let menu = match hooks::Menu::new(t, base) {
        Ok(menu) => menu,
        Err(why) => {
            tracing::warn!("native menu: off: {why}");
            return;
        }
    };
    let (rows, texts) = (menu.rows.len(), menu.texts.len());
    let left_out = plan::plan().left_out.len();
    if hooks::MENU.set(menu).is_err() {
        return;
    }
    // The tab list last: without it nothing of ours shows, so a detour that
    // cannot be placed before it leaves the menu without our tab (the ones
    // placed before it stay, as pass-throughs: with no tab of ours they
    // call the title's function and change nothing).
    let placed = [
        (
            "the sections finish",
            t.sections_finish,
            hooks::sections_finish as *const () as usize,
            &hooks::SECTIONS_FINISH,
        ),
        (
            "the presenter's update",
            t.presenter_update,
            hooks::presenter_update as *const () as usize,
            &hooks::PRESENTER_UPDATE,
        ),
        (
            "RESTORE DEFAULT",
            t.restore_default,
            hooks::restore_default as *const () as usize,
            &hooks::RESTORE_DEFAULT,
        ),
        (
            "RESTORE ALL",
            t.restore_all,
            hooks::restore_all as *const () as usize,
            &hooks::RESTORE_ALL,
        ),
        (
            "the text lookup",
            t.text_resolve,
            hooks::text_resolve as *const () as usize,
            &hooks::TEXT_RESOLVE,
        ),
        (
            "the tab list build",
            t.tab_list_build,
            hooks::tab_list_build as *const () as usize,
            &hooks::TAB_LIST_BUILD,
        ),
    ]
    .into_iter()
    .all(|(name, f, hook, original)| place(name, base, f, hook, original));
    if !placed {
        return;
    }
    larp_hle::settings::adopt_title_changes();
    println!(
        "native menu    on: a VODKA tab in the game's settings menu, up to {rows} rows ({left_out} options F10 does not list left out; a build of the tab also leaves out options a variable fixes), {texts} texts"
    );
}

fn place(name: &str, base: usize, f: Function, hook: usize, original: &AtomicUsize) -> bool {
    // SAFETY: the table is for this exact image (its hash, and compared with
    // it), mapped at `base`, and no title code runs yet; `hook` has the
    // function's signature and lives as long as the process.
    match unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
        Ok(()) => {
            tracing::debug!("hook: {name} at title+{:#x} (native menu)", f.rva);
            debug_assert_ne!(original.load(Ordering::Acquire), 0);
            true
        }
        Err(e) => {
            tracing::warn!(
                "native menu: off: {name} at title+{:#x} not placed: {e}",
                f.rva
            );
            false
        }
    }
}
