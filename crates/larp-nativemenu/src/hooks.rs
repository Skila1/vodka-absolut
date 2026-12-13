//! What runs on the title's threads: the six detours and the row slots.
//!
//! Every title object is read through [`peek`] (a page that cannot be read
//! is a failed check, not a fault) and checked before it is written; a check
//! that fails turns the rows off for the run, with one line.
//!
//! Threads. What the exe shows (build 1.0.2.1, read statically): the menu's
//! work is the settings app's update (`0x142350ff0`, which calls the
//! presenter's update) and message handling (`0x14131cf20`: the tab build
//! and its sections finish, the restore prompts), and the binding system's
//! two-way write of a row's `Value` (`0x140592520`), which calls the row's
//! listener after the write. None of these takes a lock, and the binding
//! system expects pushes from other OS threads: its notify handles a push
//! at once only on its own OS thread (a per-thread handle compared with
//! its own) and queues it under its lock on any other. Live checks saw the
//! sections finish, the presenter's update and the listener each on more
//! than one OS thread in one session. Whether two of them can run at the
//! same time (a job-system rule that runs them one after the other) was not
//! found. So nothing here relies on their being serialised:
//!
//! - our row objects are written and read one field at a time, each at its
//!   own width as one atomic access (`rows::Obj`), never through a
//!   reference to the object, so a write of the title's beside ours leaves
//!   every field one value or the other;
//! - a row's state of ours is atomics (`listed` taken by exchange, so an
//!   object is appended once; the selection it shows and the one the player
//!   asked for, `apply::RowState`); its binding path is under a lock never
//!   held across a call into the title, and every push works on a copy of
//!   it (the push helpers append the member to the path they are given);
//! - the player's change is never left out: it is recorded on the row and
//!   the row is queued for the apply thread until that takes the latest;
//! - the menu's copies of the settings block are written field by field at
//!   their width (`larp_hle::settings::keep_copies_in_step`), where the
//!   title writes them on its own side without a lock too;
//! - the settings' lock is never held across a file write
//!   (`larp_hle::settings::set` writes after it), so the short reads of the
//!   settings here (`listed`, `option`) wait for no disk.
//!
//! Defensive, not established: that the title never frees or moves the
//! presenter while one of our entries runs (the presenter is read from its
//! global at each entry, and an entry that finds another leaves it alone).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use larp_game::hooks::SettingsMenu;
use larp_game::settings::BLOCK_SIZE;
use larp_hle::settings::Listing;

use crate::apply::{self, RowState};
use crate::image::peek;
use crate::plan::{self, Section, Widget};
use crate::rows::{self, Class, Obj};
use crate::text::{self, Texts, joaat};

/// The functions as they were.
pub(crate) static TEXT_RESOLVE: AtomicUsize = AtomicUsize::new(0);
pub(crate) static TAB_LIST_BUILD: AtomicUsize = AtomicUsize::new(0);
pub(crate) static SECTIONS_FINISH: AtomicUsize = AtomicUsize::new(0);
pub(crate) static PRESENTER_UPDATE: AtomicUsize = AtomicUsize::new(0);
pub(crate) static RESTORE_DEFAULT: AtomicUsize = AtomicUsize::new(0);
pub(crate) static RESTORE_ALL: AtomicUsize = AtomicUsize::new(0);

pub(crate) static MENU: OnceLock<Menu> = OnceLock::new();

/// The most tabs the list is given one more at, and the most sections and
/// rows of a section believed (a larger count is not the list read right).
const MOST_TABS: u32 = 32;
const MOST_SECTIONS: u32 = 256;
const MOST_ROWS: u32 = 1024;

/// One row: the plan's, its object (ours, never freed: the title may hold
/// it until it releases it), whether the title lists it, the binding path
/// slot 9 last gave it, and what it shows and was asked.
pub(crate) struct Row {
    pub plan: plan::Row,
    pub class: Class,
    index: usize,
    obj: usize,
    listed: AtomicBool,
    path: Mutex<Option<Vec<u64>>>,
    pub state: RowState,
}

/// The tab, its rows and texts, and the title's functions they use, for
/// the image at `base`.
pub(crate) struct Menu {
    pub t: &'static SettingsMenu,
    pub base: usize,
    pub rows: Vec<Row>,
    /// The rows' objects in address order, with their index.
    by_obj: Vec<(usize, usize)>,
    pub texts: Texts,
    pub tab: u32,
    pub heading: u32,
    /// The copies of the class vtables (switch, whole, float) and of the two
    /// sub-objects', with the slots of ours.
    vtables: [usize; 5],
    /// A check failed: the rows are off for the run.
    off: AtomicBool,
    /// The values' revision the rows last showed.
    seen: AtomicU64,
    /// The first time of each warning was said.
    said: [AtomicBool; 6],
    /// The options the last build of the tab left out, as its line said.
    left_out: Mutex<Vec<&'static str>>,
}

/// A change the native menu asks for goes to the settings off the title's
/// thread (the file is written in it); each one the apply thread finished
/// moves this, so the rows show the values again.
pub(crate) static LOCAL: AtomicU64 = AtomicU64::new(0);

/// The settings' revision with ours.
fn revision() -> u64 {
    larp_hle::settings::revision().wrapping_add(LOCAL.load(Ordering::Acquire))
}

fn plausible(p: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_0000).contains(&p) && p.is_multiple_of(8)
}

/// Writes `v` at `at` in a title object, at its width as one access.
///
/// # Safety
/// `at` lies in a title object just read through [`peek`] (so mapped),
/// which the title writes there itself on this thread (its heap, writable),
/// aligned for `v`.
unsafe fn poke32(at: usize, v: u32) {
    debug_assert!(at.is_multiple_of(4));
    // SAFETY: by the caller.
    unsafe { std::sync::atomic::AtomicU32::from_ptr(at as *mut u32) }.store(v, Ordering::Release);
}

/// As [`poke32`], for a pointer.
///
/// # Safety
/// As [`poke32`].
unsafe fn poke64(at: usize, v: u64) {
    debug_assert!(at.is_multiple_of(8));
    // SAFETY: by the caller.
    unsafe { AtomicU64::from_ptr(at as *mut u64) }.store(v, Ordering::Release);
}

impl Menu {
    /// The tab for the table `t` of the image at `base`, whose vtables are
    /// copied from the image (compared with the table before, `image::check`).
    pub fn new(t: &'static SettingsMenu, base: usize) -> Result<Menu, String> {
        let l = &t.layout;
        let copy =
            |vt: larp_game::hooks::Vtable, ours: &[(usize, usize)]| -> Result<usize, String> {
                let mut slots: Vec<usize> = (0..vt.slots.len())
                    .map(|i| peek::<usize>(base + vt.rva + 8 * i))
                    .collect::<Option<_>>()
                    .ok_or_else(|| format!("the vtable at title+{:#x} cannot be read", vt.rva))?;
                for &(i, f) in ours {
                    slots[i] = f;
                }
                Ok(Box::leak(slots.into_boxed_slice()).as_ptr() as usize)
            };
        let class_slots = [
            (0, row_release as *const () as usize),
            (7, row_refresh as *const () as usize),
            (8, row_condition as *const () as usize),
            (9, row_notify as *const () as usize),
            (l.listener_slots / 8, listener_release as *const () as usize),
            (
                l.listener_slots / 8 + 1,
                listener_changed as *const () as usize,
            ),
        ];
        let c = t.row_classes;
        let vtables = [
            copy(c.switch, &class_slots)?,
            copy(c.whole, &class_slots)?,
            copy(c.float, &class_slots)?,
            copy(c.sub_08, &[(0, row_release_08 as *const () as usize)])?,
            copy(c.sub_10, &[(0, row_release_10 as *const () as usize)])?,
        ];
        let size = l
            .row_size_switch
            .max(l.row_size_number)
            .next_multiple_of(16);
        let plan = plan::plan();
        let rows: Vec<Row> = plan
            .rows
            .into_iter()
            .enumerate()
            .map(|(index, p)| {
                // 16-aligned, as the title's row pool hands rows out; never
                // referenced again but through `rows::Obj`.
                let obj = Box::leak(vec![0u128; size / 16].into_boxed_slice()).as_mut_ptr();
                Row {
                    class: Class::of(p.widget),
                    plan: p,
                    index,
                    obj: obj as usize,
                    listed: AtomicBool::new(false),
                    path: Mutex::new(None),
                    state: RowState::new(),
                }
            })
            .collect();
        let mut by_obj: Vec<(usize, usize)> =
            rows.iter().enumerate().map(|(i, r)| (r.obj, i)).collect();
        by_obj.sort_unstable();
        let mut keys = vec![joaat(plan::TAB_HEADING)];
        keys.extend(Section::ALL.map(Section::key));
        for r in &rows {
            keys.push(r.plan.label);
            keys.push(r.plan.about);
            if r.plan.widget == Widget::Stepper {
                keys.extend((0..r.plan.entries() as u32).map(|n| r.plan.values + n));
            }
        }
        let texts = Texts::new(keys);
        texts.set(joaat(plan::TAB_HEADING), text::intern("VODKA"));
        for s in Section::ALL {
            texts.set(s.key(), text::intern(s.heading()));
        }
        for r in &rows {
            texts.set(r.plan.label, text::intern(&rows::label_text(&r.plan)));
        }
        let menu = Menu {
            t,
            base,
            rows,
            by_obj,
            texts,
            tab: joaat(plan::TAB),
            heading: joaat(plan::TAB_HEADING),
            vtables,
            off: AtomicBool::new(false),
            seen: AtomicU64::new(u64::MAX),
            said: Default::default(),
            left_out: Mutex::new(Vec::new()),
        };
        menu.refresh_texts(&larp_hle::settings::listed());
        Ok(menu)
    }

    fn row_at(&self, obj: usize) -> Option<&Row> {
        let i = self.by_obj.binary_search_by_key(&obj, |&(o, _)| o).ok()?;
        Some(&self.rows[self.by_obj[i].1])
    }

    fn is_off(&self) -> bool {
        self.off.load(Ordering::Acquire)
    }

    /// The rows are off for the run, for `why`.
    fn turn_off(&self, why: &str) {
        if !self.off.swap(true, Ordering::AcqRel) {
            tracing::warn!("native menu: {why}; the tab's rows are off for this run");
        }
    }

    /// Says `what` the first time only (`which` of [`Menu::said`]).
    fn once(&self, which: usize, what: impl FnOnce() -> String) {
        if !self.said[which].swap(true, Ordering::AcqRel) {
            tracing::warn!("native menu: {}", what());
        }
    }

    fn presenter(&self) -> Option<usize> {
        peek::<usize>(self.base + self.t.presenter).filter(|&p| p != 0)
    }

    /// The texts that follow the values: descriptions and the entries.
    fn refresh_texts(&self, listings: &[Listing]) {
        for r in &self.rows {
            let Some(l) = listings.iter().find(|l| l.def.key == r.plan.def.key) else {
                continue;
            };
            self.texts
                .set(r.plan.about, text::intern(&rows::about_text(&r.plan, l)));
            if r.plan.widget == Widget::Stepper {
                for n in 0..r.plan.entries() {
                    self.texts.set(
                        r.plan.values + n as u32,
                        text::intern(&rows::entry_text(l, n)),
                    );
                }
            }
        }
    }

    /// Whether row `r` is shown now: no variable fixes it (decided when its
    /// tab is built, never while it is shown: the title's list does not take
    /// a row coming or going in a tab of ours). An option whose change waits
    /// for the next start is a row as in F10: the change is saved, the row
    /// shows the value saved, its description says when it takes effect.
    fn shown(l: &Listing) -> bool {
        l.fixed_by.is_none()
    }

    /// After the title's tab list build for `presenter`: our tab after the
    /// title's, through the title's own add.
    fn add_tab(&self, presenter: usize) {
        if self.is_off() {
            return;
        }
        let l = &self.t.layout;
        if self.presenter() != Some(presenter) {
            self.once(0, || format!("the tab list was built for {presenter:#x}, not the open menu's presenter: no tab added"));
            return;
        }
        let list = presenter + l.presenter_tabs;
        let (Some(cap), Some(count), Some(items)) = (
            peek::<u32>(list + l.tabs_capacity),
            peek::<u32>(list + l.tabs_count),
            peek::<usize>(list + l.tabs_items),
        ) else {
            return self.turn_off("the menu's tab list cannot be read");
        };
        if count > cap || cap > 256 || (count > 0 && !plausible(items)) {
            return self.turn_off(&format!(
                "the menu's tab list reads as {count} of {cap} at {items:#x}"
            ));
        }
        for i in 0..count as usize {
            match peek::<usize>(items + 8 * i)
                .filter(|&it| plausible(it))
                .and_then(|it| peek::<u32>(it + l.tab_id))
            {
                Some(id) if id == self.tab => return,
                Some(_) => {}
                None => return self.turn_off("a tab of the menu's list cannot be read"),
            }
        }
        if count >= MOST_TABS {
            return self.once(1, || {
                format!("the menu has {count} tabs already: no tab added")
            });
        }
        self.refresh_texts(&larp_hle::settings::listed());
        let id = self.tab;
        // SAFETY: the title's add, compared with the table (`image::check`),
        // with its own arguments, on the thread that builds the list (the
        // title calls it there itself); `id` outlives the call.
        unsafe {
            let add: extern "system" fn(usize, *const u32, u32, u32, u32) =
                std::mem::transmute(self.base + self.t.add_tab.rva);
            add(presenter, &id, id, self.heading, self.t.keys.layout_default);
        }
        if peek::<u32>(list + l.tabs_count) != Some(count + 1) {
            self.turn_off("the title's add did not add the tab");
        }
    }

    /// Before the title finishes the sections of a tab's build: if it is
    /// ours, our rows in its sections.
    fn append(&self, builder: usize) {
        if self.is_off() {
            return;
        }
        let l = &self.t.layout;
        let Some(presenter) = self.presenter() else {
            return;
        };
        if builder != presenter + l.presenter_builder {
            return self.once(2, || {
                format!("sections finished for builder {builder:#x}, not the open menu's")
            });
        }
        if peek::<u32>(builder + l.builder_tab) != Some(self.tab) {
            return;
        }
        let listings = larp_hle::settings::listed();
        self.refresh_texts(&listings);
        self.seen.store(revision(), Ordering::Release);
        self.say_left_out(&listings);
        let mut listed = 0usize;
        for section in Section::ALL {
            let mine: Vec<(&Row, &Listing)> = self
                .rows
                .iter()
                .filter(|r| r.plan.section == section)
                .filter_map(|r| {
                    listings
                        .iter()
                        .find(|l| l.def.key == r.plan.def.key)
                        .map(|l| (r, l))
                })
                .filter(|(_, l)| Self::shown(l))
                .collect();
            if mine.is_empty() {
                continue;
            }
            let (Some(count), Some(cap)) = (
                peek::<u32>(builder + l.builder_sections_count),
                peek::<u32>(builder + l.builder_sections_capacity),
            ) else {
                return self.turn_off("the builder's sections cannot be read");
            };
            if count > cap || cap > MOST_SECTIONS {
                return self.turn_off(&format!("the builder's sections read as {count} of {cap}"));
            }
            let wanted = [section.key(), section.priority()];
            // SAFETY: the title's section get, compared with the table, with
            // the builder it is finishing, on its thread; `wanted` outlives it.
            let s = unsafe {
                let get: extern "system" fn(usize, *const [u32; 2]) -> usize =
                    std::mem::transmute(self.base + self.t.section_get.rva);
                get(builder, &wanted)
            };
            if !plausible(s) || peek::<u32>(s + l.section_key) != Some(section.key()) {
                return self.turn_off(&format!(
                    "the section got for {:#010x} is {s:#x}",
                    section.key()
                ));
            }
            for (r, listing) in mine {
                // Taken by exchange: an object is appended once, whichever
                // thread finishes a build.
                if r.listed
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    self.once(3, || {
                        format!(
                            "the row of {} is still listed from an earlier build: not listed again",
                            r.plan.def.key
                        )
                    });
                    continue;
                }
                let (Some(mut cap), Some(count)) = (peek::<u32>(s), peek::<u32>(s + 4)) else {
                    r.listed.store(false, Ordering::Release);
                    return self.turn_off("a section's rows cannot be read");
                };
                if count > cap || cap > MOST_ROWS {
                    r.listed.store(false, Ordering::Release);
                    return self.turn_off(&format!("a section's rows read as {count} of {cap}"));
                }
                if count == cap {
                    // The title's own growth: half again, at least one.
                    let want = cap + (cap / 2).max(1);
                    // SAFETY: the title's array growth, compared with the
                    // table, on the section's `{capacity, count, rows}`, as
                    // the title's row append calls it on this thread.
                    unsafe {
                        let grow: extern "system" fn(usize, u32) =
                            std::mem::transmute(self.base + self.t.array_grow.rva);
                        grow(s, want);
                    }
                    cap = peek::<u32>(s).unwrap_or(0);
                    if cap < want {
                        r.listed.store(false, Ordering::Release);
                        return self.turn_off("a section's rows did not grow");
                    }
                }
                let Some(items) = peek::<usize>(s + 8).filter(|&p| plausible(p)) else {
                    r.listed.store(false, Ordering::Release);
                    return self.turn_off("a section has no rows array");
                };
                let shown = r.state.current(&r.plan, listing);
                let obj = self.obj(r);
                rows::init(obj, l, &self.t.keys, &r.plan, self.vtables_of(r.class));
                rows::write_numbers(obj, l, r.class, shown);
                *r.path.lock().unwrap_or_else(|e| e.into_inner()) = None;
                // SAFETY: the section's rows array was read above with room
                // for one more (`count < cap`), 8-aligned (`plausible`); its
                // count follows, as the title's own append writes them, on
                // this thread.
                unsafe {
                    poke64(items + 8 * count as usize, r.obj as u64);
                    poke32(s + 4, count + 1);
                }
                listed += 1;
            }
        }
        println!("native menu    the VODKA tab built: {listed} rows");
    }

    /// The rows a build of the tab leaves out (the options a variable fixes
    /// in this run) and why: one line when that differs from the last
    /// build's.
    fn say_left_out(&self, listings: &[Listing]) {
        let out: Vec<(&Row, &Listing)> = self
            .rows
            .iter()
            .filter_map(|r| {
                listings
                    .iter()
                    .find(|l| l.def.key == r.plan.def.key)
                    .map(|l| (r, l))
            })
            .filter(|(_, l)| !Self::shown(l))
            .collect();
        let keys: Vec<&'static str> = out.iter().map(|(r, _)| r.plan.def.key).collect();
        let mut said = self.left_out.lock().unwrap_or_else(|e| e.into_inner());
        if *said == keys {
            return;
        }
        *said = keys;
        let why: Vec<String> = out
            .iter()
            .map(|(r, l)| match l.fixed_by {
                Some(var) => format!("{} (fixed by {var})", r.plan.def.key),
                None => r.plan.def.key.to_owned(),
            })
            .collect();
        println!(
            "native menu    left out of the VODKA tab in this run: {}",
            if why.is_empty() {
                "none".to_owned()
            } else {
                why.join(", ")
            }
        );
    }

    /// At the open menu's update: values changes of ours made current go
    /// into the menu's copies of the block; rows whose value changed
    /// elsewhere (F10, the file, a refused change) show it. A row whose
    /// player's change the apply thread has not given yet keeps showing that
    /// change (the apply thread's answer moves the revision again).
    fn update(&self, presenter: usize) {
        if self.is_off() {
            return;
        }
        self.keep_copies(presenter);
        let now = revision();
        if self.seen.load(Ordering::Acquire) == now || self.presenter() != Some(presenter) {
            return;
        }
        self.seen.store(now, Ordering::Release);
        let listings = larp_hle::settings::listed();
        self.refresh_texts(&listings);
        for r in self
            .rows
            .iter()
            .filter(|r| r.listed.load(Ordering::Acquire) && !r.state.pending())
        {
            let Some(l) = listings.iter().find(|l| l.def.key == r.plan.def.key) else {
                continue;
            };
            let shown = r.state.current(&r.plan, l);
            // By the row's bytes: a float row's f32 is never the f64 it came from.
            let held = rows::read_value(self.obj(r), &self.t.layout, r.class);
            if rows::bits(r.class, held) != rows::bits(r.class, shown.value) {
                self.push(r, shown);
            }
        }
    }

    /// The fields changes of ours made current (on the native rows, in F10,
    /// F7) into both of the open menu's copies of the settings block
    /// (`larp_hle::settings::keep_copies_in_step`): the working copy its
    /// close compares with the current block and commits, and the open copy
    /// the player's discard puts back and sets. Neither then carries an
    /// older value of ours back, and a change of ours alone leaves no
    /// difference for the close to find.
    fn keep_copies(&self, presenter: usize) {
        if !larp_hle::settings::copies_waiting() || self.presenter() != Some(presenter) {
            return;
        }
        let l = &self.t.layout;
        let copies = [
            presenter + l.presenter_working,
            presenter + l.presenter_at_open,
        ];
        // Both whole blocks readable (so mapped) before any field is written.
        let mut probe = vec![0u8; BLOCK_SIZE];
        if copies
            .iter()
            .any(|&c| !crate::image::read_into(c, &mut probe))
        {
            return self.turn_off("the menu's copy of the settings cannot be read");
        }
        // SAFETY: two settings blocks inside the open menu's presenter
        // (offsets of the table, checked against the image), just read; the
        // title writes the same copies on its side, field by field as this.
        let kept =
            unsafe { larp_hle::settings::keep_copies_in_step(&copies.map(|c| c as *mut u8)) };
        if kept.is_empty() {
            return;
        }
        let kept: Vec<String> = kept
            .iter()
            .map(|a| format!("{}={}", a.key, a.text))
            .collect();
        println!(
            "native menu    the game's menu copies now hold: {} (a change of VODKA's)",
            kept.join(", ")
        );
    }

    /// The row's object, field by field.
    fn obj(&self, r: &Row) -> Obj {
        let l = &self.t.layout;
        // SAFETY: ours, 16-aligned, at least this size, for the process (leaked).
        unsafe { Obj::new(r.obj, l.row_size_switch.max(l.row_size_number)) }
    }

    fn vtables_of(&self, class: Class) -> [usize; 3] {
        let v = self.vtables[match class {
            Class::Switch => 0,
            Class::Whole => 1,
            Class::Float => 2,
        }];
        [v, self.vtables[3], self.vtables[4]]
    }

    /// Row `r` shows `s`: through the title's push of its class with the
    /// binding path slot 9 gave the row, which also tells the bound widgets;
    /// written straight into it while it has no path or the binding system
    /// is not there (the push would then write nothing).
    fn push(&self, r: &Row, s: rows::Shown) {
        let l = &self.t.layout;
        let path = r.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let bindings = peek::<usize>(self.base + self.t.bind_system).unwrap_or(0);
        let (Some(mut path), true) = (path, bindings != 0) else {
            rows::write_numbers(self.obj(r), l, r.class, s);
            return;
        };
        // The copy's data pointer is the copy's own elements.
        path[0] = path.as_ptr() as u64 + l.path_elements as u64;
        let at = path.as_mut_ptr() as usize;
        for (off, member, bits) in rows::bound(l, &self.t.keys, r.class, s) {
            let field = r.obj + off;
            // SAFETY: the title's push of the row's class (compared with the
            // table), on the UI side where it pushes its own rows' values,
            // with a field of our row and a binding path of ours laid out as
            // the title's (checked in `row_notify`; the push appends the
            // member to it and takes it off again).
            unsafe {
                match r.class {
                    Class::Switch => {
                        let f: extern "system" fn(usize, u8, usize, u32) =
                            std::mem::transmute(self.base + self.t.push_u8.rva);
                        f(field, bits as u8, at, member);
                    }
                    Class::Whole => {
                        let f: extern "system" fn(usize, u32, usize, u32) =
                            std::mem::transmute(self.base + self.t.push_u32.rva);
                        f(field, bits, at, member);
                    }
                    Class::Float => {
                        let f: extern "system" fn(usize, f32, usize, u32) =
                            std::mem::transmute(self.base + self.t.push_f32.rva);
                        f(field, f32::from_bits(bits), at, member);
                    }
                }
            }
        }
    }

    /// Pushes the row's `Enabled` and `CanRestoreDefault` as the title's
    /// slot 9 does first (always enabled; `CanRestoreDefault` 0). So on our
    /// tab the title's RESTORE DEFAULT prompt is dim and its key does
    /// nothing (live check of 2026-12-13: Space on a VODKA row, no line, the
    /// row and the file unchanged); the restore detours below are not
    /// reached there. Lighting the prompt is future work.
    fn push_flags(&self, r: &Row) {
        let l = &self.t.layout;
        let path = r.path.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let bindings = peek::<usize>(self.base + self.t.bind_system).unwrap_or(0);
        let (Some(mut path), true) = (path, bindings != 0) else {
            let obj = self.obj(r);
            obj.put8(l.row_enabled, 1);
            obj.put8(l.row_can_restore, 0);
            return;
        };
        path[0] = path.as_ptr() as u64 + l.path_elements as u64;
        let at = path.as_mut_ptr() as usize;
        for (off, member, v) in [
            (l.row_can_restore, self.t.keys.can_restore, 0u8),
            (l.row_enabled, self.t.keys.enabled, 1),
        ] {
            // SAFETY: as in `push`, with the u8 push.
            unsafe {
                let f: extern "system" fn(usize, u8, usize, u32) =
                    std::mem::transmute(self.base + self.t.push_u8.rva);
                f(r.obj + off, v, at, member);
            }
        }
    }

    /// Whether `path` is a binding path laid out as the title's: its data
    /// pointer at its own elements, its length its count, room for the
    /// member a push appends.
    fn path_ok(&self, path: usize) -> Option<Vec<u64>> {
        let l = &self.t.layout;
        let data = peek::<usize>(path)?;
        let len = peek::<u64>(path + l.path_length)?;
        let count = peek::<i32>(path + l.path_count)?;
        let fits = count > 0
            && (count as usize) < l.path_capacity
            && len == count as u64
            && data == path + l.path_elements;
        if !fits {
            return None;
        }
        let mut copy = vec![0u64; l.path_size.div_ceil(8)];
        // SAFETY: a `Vec<u64>` viewed as its bytes to be filled.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr().cast::<u8>(), l.path_size) };
        crate::image::read_into(path, bytes).then_some(copy)
    }

    /// `pick` is asked for on row `r` (the player's change, or a restore
    /// prompt's `default`): shown at once, and given to the settings by the
    /// apply thread.
    fn choose(&self, r: &Row, shown: rows::Shown, queue: bool) {
        self.push(r, shown);
        if queue && !apply::queue(r.index) {
            apply::give_up(&r.state);
            if let Some(l) = larp_hle::settings::option(r.plan.def.key) {
                self.push(r, r.state.current(&r.plan, &l));
            }
        }
    }

    /// Whether the tab the menu at `presenter` shows is ours (`None`: its
    /// builder cannot be read).
    fn our_tab_shown(&self, presenter: usize) -> Option<bool> {
        let l = &self.t.layout;
        peek::<u32>(presenter + l.presenter_builder + l.builder_tab).map(|id| id == self.tab)
    }

    /// RESTORE DEFAULT on our tab: the focused row to `default` (not reached
    /// while the prompt is dim, `push_flags`).
    fn restore_focused(&self, presenter: usize) {
        if self.is_off() {
            return;
        }
        let l = &self.t.layout;
        let found = peek::<u32>(presenter + l.presenter_focus)
            .and_then(|focus| focused_row(l, presenter + l.presenter_builder, focus));
        match found.and_then(|row| self.row_at(row)) {
            Some(r) if r.listed.load(Ordering::Acquire) => {
                let (shown, queue) = r.state.choose(&r.plan, None);
                self.choose(r, shown, queue);
            }
            _ => self.once(5, || {
                "RESTORE DEFAULT on the VODKA tab found no row of its own focused: nothing restored"
                    .to_owned()
            }),
        }
    }

    /// RESTORE ALL on our tab: every row listed to `default` (its prompt is
    /// dim there too, `push_flags`).
    fn restore_every(&self) {
        if self.is_off() {
            return;
        }
        for r in self
            .rows
            .iter()
            .filter(|r| r.listed.load(Ordering::Acquire))
        {
            let (shown, queue) = r.state.choose(&r.plan, None);
            self.choose(r, shown, queue);
        }
    }
}

/// The row the title's RESTORE DEFAULT walks to: the `focus`-th shown row
/// of the builder at `builder` (sections in the builder's order, those
/// with a shown row; rows whose state is not 2), as the title's walk counts
/// them. `None` where the builder's lists cannot be read or are too long to
/// be read right.
fn focused_row(l: &larp_game::hooks::MenuLayout, builder: usize, focus: u32) -> Option<usize> {
    let count = peek::<u32>(builder + l.builder_sections_count)?;
    let sections = peek::<usize>(builder + l.builder_sections)?;
    if count > MOST_SECTIONS || (count > 0 && !plausible(sections)) {
        return None;
    }
    let mut seen = 0u32;
    for i in 0..count as usize {
        let s = sections + i * l.section_size;
        if peek::<u8>(s + l.section_shown)? != 1 {
            continue;
        }
        let rows = peek::<u32>(s + 4)?;
        let items = peek::<usize>(s + 8)?;
        if rows > MOST_ROWS || (rows > 0 && !plausible(items)) {
            return None;
        }
        for j in 0..rows as usize {
            let row = peek::<usize>(items + 8 * j).filter(|&r| plausible(r))?;
            if peek::<u8>(row + l.row_state)? == 2 {
                continue;
            }
            if seen == focus {
                return Some(row);
            }
            seen += 1;
        }
    }
    None
}

// ---------------------------------------------------------------- detours

/// In place of the text lookup: the title's, then ours for a key of ours it
/// has none for.
pub(crate) extern "system" fn text_resolve(ctx: usize, hash: u32, flag: usize) -> *const u8 {
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, u32, usize) -> *const u8 =
        unsafe { std::mem::transmute(TEXT_RESOLVE.load(Ordering::Acquire)) };
    let found = original(ctx, hash, flag);
    let Some(m) = MENU.get() else { return found };
    let (answer, theirs) = m
        .texts
        .answer(found, (m.base + m.t.text_missing) as *const u8, hash);
    if theirs {
        tracing::warn!(
            "native menu: the title has a text of its own for key {hash:#010x}: its text is shown there, not ours"
        );
    }
    answer
}

/// In place of the tab list build: the title's tabs, then ours; the title's
/// menu has just made its copies of the current settings block to edit.
pub(crate) extern "system" fn tab_list_build(presenter: usize) {
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) =
        unsafe { std::mem::transmute(TAB_LIST_BUILD.load(Ordering::Acquire)) };
    original(presenter);
    let Some(m) = MENU.get() else {
        larp_hle::settings::title_menu_opened(None);
        return;
    };
    // The copy the menu made at its open, as it holds it (its working copy
    // is made from it).
    let mut copy = vec![0u8; BLOCK_SIZE];
    let read = m.presenter() == Some(presenter)
        && crate::image::read_into(presenter + m.t.layout.presenter_at_open, &mut copy);
    larp_hle::settings::title_menu_opened(read.then_some(copy.as_slice()));
    m.add_tab(presenter);
}

/// In place of the sections finish: our rows first, if the tab is ours.
pub(crate) extern "system" fn sections_finish(builder: usize, count: usize) -> u32 {
    if let Some(m) = MENU.get() {
        m.append(builder);
    }
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize) -> u32 =
        unsafe { std::mem::transmute(SECTIONS_FINISH.load(Ordering::Acquire)) };
    original(builder, count)
}

/// In place of the open menu's update: values changed elsewhere first.
pub(crate) extern "system" fn presenter_update(presenter: usize) {
    if let Some(m) = MENU.get() {
        m.update(presenter);
    }
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) =
        unsafe { std::mem::transmute(PRESENTER_UPDATE.load(Ordering::Acquire)) };
    original(presenter);
}

/// In place of RESTORE DEFAULT: a guard that keeps the title's restore from
/// ever touching a row of ours (it would restore the row's setting node,
/// which is zeroed on our rows: a fault). On our tab, its focused row to
/// `default`; the title's own elsewhere; where the shown tab cannot be read,
/// nothing. Not reached on our tab today: the prompt is dim there and its
/// key does nothing (`push_flags`).
pub(crate) extern "system" fn restore_default(presenter: usize) {
    if let Some(m) = MENU.get() {
        match m.our_tab_shown(presenter) {
            Some(false) => {}
            Some(true) => return m.restore_focused(presenter),
            None => return,
        }
    }
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) =
        unsafe { std::mem::transmute(RESTORE_DEFAULT.load(Ordering::Acquire)) };
    original(presenter);
}

/// In place of RESTORE ALL: the same guard as [`restore_default`]. On our
/// tab, every row of ours to `default`; the title's own elsewhere; where the
/// shown tab cannot be read, nothing. Its prompt is drawn dim on our tab
/// too; whether its key reaches this there was not checked in the game.
pub(crate) extern "system" fn restore_all(presenter: usize) {
    if let Some(m) = MENU.get() {
        match m.our_tab_shown(presenter) {
            Some(false) => {}
            Some(true) => return m.restore_every(),
            None => return,
        }
    }
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) =
        unsafe { std::mem::transmute(RESTORE_ALL.load(Ordering::Acquire)) };
    original(presenter);
}

// ---------------------------------------------------------------- row slots
//
// The title calls these through the vtable copies of our row objects only:
// `row` is one of them (looked up, never trusted).

/// Slot 0 of the class and of the sub-objects: the title releases the row
/// (at every build of the tab and at the menu's close). Ours is kept for
/// the next build: nothing goes to the title's row pool.
fn release(row: usize) {
    if let Some(r) = MENU.get().and_then(|m| m.row_at(row)) {
        *r.path.lock().unwrap_or_else(|e| e.into_inner()) = None;
        r.listed.store(false, Ordering::Release);
    }
}

extern "system" fn row_release(row: usize, _flag: u32) -> usize {
    release(row);
    row
}

extern "system" fn row_release_08(this: usize, _flag: u32) -> usize {
    release(this.wrapping_sub(8));
    this.wrapping_sub(8)
}

extern "system" fn row_release_10(this: usize, _flag: u32) -> usize {
    release(this.wrapping_sub(0x10));
    this.wrapping_sub(0x10)
}

extern "system" fn listener_release(listener: usize, _flag: u32) -> usize {
    let Some(m) = MENU.get() else { return listener };
    let row = listener.wrapping_sub(m.t.layout.row_listener);
    release(row);
    row
}

/// Slot 7: the row's numbers from the setting, without telling the widgets.
extern "system" fn row_refresh(row: usize) {
    let Some(m) = MENU.get() else { return };
    let Some(r) = m.row_at(row) else { return };
    let Some(l) = larp_hle::settings::option(r.plan.def.key) else {
        return;
    };
    rows::write_numbers(m.obj(r), &m.t.layout, r.class, r.state.current(&r.plan, &l));
}

/// Slot 8: whether the row is shown. Ours always are (a row not to be shown
/// is not listed at all).
extern "system" fn row_condition(row: usize) -> u8 {
    if let Some(m) = MENU.get()
        && let Some(r) = m.row_at(row)
    {
        let obj = m.obj(r);
        obj.put8(m.t.layout.row_state, 0);
        obj.put8(m.t.layout.row_enabled, 1);
    }
    1
}

/// Slot 9: the row is realised with binding path `path`: kept for later
/// pushes, and the row's values pushed through it.
extern "system" fn row_notify(row: usize, path: usize) {
    let Some(m) = MENU.get() else { return };
    let Some(r) = m.row_at(row) else { return };
    let Some(l) = larp_hle::settings::option(r.plan.def.key) else {
        return;
    };
    let shown = r.state.current(&r.plan, &l);
    let copy = m.path_ok(path);
    let have = copy.is_some();
    *r.path.lock().unwrap_or_else(|e| e.into_inner()) = copy;
    if !have {
        rows::write_numbers(m.obj(r), &m.t.layout, r.class, shown);
        return;
    }
    m.push_flags(r);
    m.push(r, shown);
}

/// The listener's slot 1, after the title wrote the player's change into
/// the row's `Value`: the option's choice it stands for is recorded on the
/// row and shown, and the apply thread gives it to the settings.
extern "system" fn listener_changed(listener: usize, member: *const u32, _kind: u8, _at: usize) {
    let Some(m) = MENU.get() else { return };
    let Some(r) = m.row_at(listener.wrapping_sub(m.t.layout.row_listener)) else {
        return;
    };
    if m.is_off() || peek::<u32>(member as usize) != Some(m.t.keys.value) {
        return;
    }
    let value = rows::read_value(m.obj(r), &m.t.layout, r.class);
    let (shown, queue) = r.state.player(&r.plan, value);
    m.choose(r, shown, queue);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::table;

    /// The walk RESTORE DEFAULT's detour makes to the focused row, over
    /// sections and rows laid out as the title's (in this process's memory):
    /// sections without a shown row and hidden rows are not counted.
    #[test]
    fn the_focused_row_as_the_titles_walk_counts_it() {
        let l = &table().layout;
        // Six rows: state 0, 2 (hidden), 0 | 0, 0 | 0.
        let mut rows: Vec<Vec<u64>> = (0..6).map(|_| vec![0u64; 0x80 / 8]).collect();
        // SAFETY: inside a test buffer of ours.
        unsafe { *(rows[1].as_mut_ptr() as *mut u8).add(l.row_state) = 2 };
        let addr = |r: &Vec<u64>| r.as_ptr() as u64;
        let lists = [
            vec![addr(&rows[0]), addr(&rows[1]), addr(&rows[2])],
            vec![addr(&rows[3]), addr(&rows[4])],
            vec![addr(&rows[5])],
        ];
        // Three sections: shown, not shown, shown.
        let mut sections = vec![0u64; 3 * l.section_size / 8];
        for (i, (list, shown)) in lists.iter().zip([1u8, 0, 1]).enumerate() {
            let s = i * l.section_size / 8;
            sections[s] = u64::from(list.len() as u32) | (u64::from(list.len() as u32) << 32);
            sections[s + 1] = list.as_ptr() as u64;
            // SAFETY: inside the section of a test buffer.
            unsafe {
                *(sections.as_mut_ptr() as *mut u8).add(i * l.section_size + l.section_shown) =
                    shown
            };
        }
        let mut builder = vec![0u64; 0x240 / 8];
        // SAFETY: inside a test buffer.
        unsafe {
            let b = builder.as_mut_ptr() as *mut u8;
            *(b.add(l.builder_sections_count) as *mut u32) = 3;
            *(b.add(l.builder_sections) as *mut u64) = sections.as_ptr() as u64;
        }
        let at = builder.as_ptr() as usize;
        assert_eq!(focused_row(l, at, 0), Some(addr(&rows[0]) as usize));
        assert_eq!(
            focused_row(l, at, 1),
            Some(addr(&rows[2]) as usize),
            "the hidden one is not counted"
        );
        assert_eq!(
            focused_row(l, at, 2),
            Some(addr(&rows[5]) as usize),
            "the section without a shown row is not"
        );
        assert_eq!(focused_row(l, at, 3), None);
        // A count no list has is not read.
        // SAFETY: inside a test buffer.
        unsafe {
            *((builder.as_mut_ptr() as *mut u8).add(l.builder_sections_count) as *mut u32) = 100_000
        };
        assert_eq!(focused_row(l, at, 0), None);
    }
}
