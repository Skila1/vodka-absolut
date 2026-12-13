//! What a row shows and what the player asked of it, and the thread the
//! changes reach the settings on.
//!
//! A row's state is atomics only: the title's threads (its listener call,
//! its row slots, the presenter's update, the restore prompts) and the
//! "nativemenu: apply" thread read and write it without a lock. The player's
//! change is recorded on the row as the latest selection asked for (never
//! dropped: a later one replaces it, and the row is queued for the apply
//! thread once until that thread takes it); the apply thread takes the
//! latest and gives it to `larp_hle::settings::set`, which writes the file,
//! off the title's threads. A slider dragged through many values asks for
//! many and the file is written for the few the apply thread takes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};

use larp_game::settings::When;
use larp_hle::settings::{Listing, SetError};

use crate::plan;
use crate::rows::{self, Shown};

/// An option's choice: one of its choices, or `None`, `default`.
pub(crate) type Pick = Option<usize>;

/// A selection in one `u32`: 0 none known, 1 `default`, `2 + i` choice `i`.
fn encode(pick: Pick) -> u32 {
    pick.map_or(1, |i| i as u32 + 2)
}

fn decode(v: u32) -> Option<Pick> {
    match v {
        0 => None,
        1 => Some(None),
        n => Some(Some((n - 2) as usize)),
    }
}

/// One row's state.
pub(crate) struct RowState {
    /// The selection the row shows now (as [`encode`]), and the number the
    /// option's `default` stands for as the settings last said it (f64 bits;
    /// NaN where unknown).
    shown: AtomicU32,
    default_value: AtomicU64,
    /// The latest selection asked for, how many were asked and how many of
    /// them the apply thread has given to the settings, and whether the row
    /// waits in the apply thread's queue.
    want: AtomicU32,
    asked: AtomicU32,
    done: AtomicU32,
    queued: AtomicBool,
}

impl RowState {
    pub fn new() -> RowState {
        RowState {
            shown: AtomicU32::new(0),
            default_value: AtomicU64::new(f64::NAN.to_bits()),
            want: AtomicU32::new(0),
            asked: AtomicU32::new(0),
            done: AtomicU32::new(0),
            queued: AtomicBool::new(false),
        }
    }

    /// A selection asked for has not been given to the settings yet: the
    /// row shows that one, not the settings' value.
    pub fn pending(&self) -> bool {
        self.asked.load(Ordering::Acquire) != self.done.load(Ordering::Acquire)
    }

    fn default_value(&self) -> Option<f64> {
        let v = f64::from_bits(self.default_value.load(Ordering::Acquire));
        (!v.is_nan()).then_some(v)
    }

    /// What `row` shows while the selection it shows is its own.
    fn own(&self, row: &plan::Row) -> Option<Shown> {
        decode(self.shown.load(Ordering::Acquire))
            .map(|pick| rows::shown_pick(row, pick, self.default_value()))
    }

    /// What `row` shows now for option `l`: the selection asked for while it
    /// is pending, else the settings' value, which it then shows.
    pub fn current(&self, row: &plan::Row, l: &Listing) -> Shown {
        if self.pending()
            && let Some(own) = self.own(row)
        {
            return own;
        }
        self.default_value
            .store(l.value.unwrap_or(f64::NAN).to_bits(), Ordering::Release);
        self.shown.store(encode(l.wanted), Ordering::Release);
        rows::shown(row, l)
    }

    /// The player gave `row` the value `value` (the title wrote it into the
    /// row): the choice it stands for, from the selection the row showed
    /// (a slider moves from where it was shown, not from the settings'
    /// value, which may lag behind), is asked for. What the row is to show,
    /// and whether the row is to be queued for the apply thread.
    pub fn player(&self, row: &plan::Row, value: f64) -> (Shown, bool) {
        let before = self.own(row);
        match rows::pick(row, value, before.map_or(value, |b| b.value)) {
            Some(pick) => self.choose(row, pick),
            None => (
                before.unwrap_or_else(|| rows::shown_pick(row, None, self.default_value())),
                false,
            ),
        }
    }

    /// `pick` is asked for on `row` (the player's, or a restore prompt's):
    /// what the row is to show, and whether to queue it.
    pub fn choose(&self, row: &plan::Row, pick: Pick) -> (Shown, bool) {
        self.shown.store(encode(pick), Ordering::Release);
        self.want.store(encode(pick), Ordering::Release);
        self.asked.fetch_add(1, Ordering::AcqRel);
        let queue = !self.queued.swap(true, Ordering::AcqRel);
        (rows::shown_pick(row, pick, self.default_value()), queue)
    }

    /// The apply thread takes the latest selection asked for (the row may be
    /// queued again from now on), and how many were asked by then.
    fn take(&self) -> (u32, Option<Pick>) {
        self.queued.store(false, Ordering::SeqCst);
        let asked = self.asked.load(Ordering::Acquire);
        (asked, decode(self.want.load(Ordering::Acquire)))
    }

    /// The selections up to `asked` were given to the settings.
    fn given(&self, asked: u32) {
        self.done.store(asked, Ordering::Release);
    }
}

/// The apply thread's work for one queued row: the latest selection of
/// option `key` to the settings through `set`. Returns the settings' answer
/// (`None`: nothing was asked).
pub(crate) fn apply_one(
    state: &RowState,
    key: &'static str,
    set: impl FnOnce(&'static str, Pick) -> Result<When, SetError>,
) -> Option<Result<When, SetError>> {
    let (asked, pick) = state.take();
    let answer = pick.map(|pick| set(key, pick));
    state.given(asked);
    answer
}

/// Queues row `index` for the apply thread; false if there is no such
/// thread (the native menu then changes nothing).
pub(crate) fn queue(index: usize) -> bool {
    static TX: OnceLock<Option<Sender<usize>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<usize>();
        let spawned = std::thread::Builder::new()
            .name("nativemenu: apply".into())
            .spawn(move || {
                for index in rx {
                    let Some(r) = crate::hooks::MENU.get().and_then(|m| m.rows.get(index)) else {
                        continue;
                    };
                    let key = r.plan.def.key;
                    let answer = apply_one(&r.state, key, |key, pick| {
                        larp_hle::settings::set(key, pick, "native menu")
                    });
                    if let Some(Err(e)) = answer {
                        tracing::info!(
                            "native menu: {key} not changed ({e:?}); the row shows its value again"
                        );
                    }
                    // The rows read the values again (also those that waited for this).
                    crate::hooks::LOCAL.fetch_add(1, Ordering::AcqRel);
                }
            });
        match spawned {
            Ok(_) => Some(tx),
            Err(e) => {
                tracing::warn!(
                    "native menu: no thread for its changes ({e}): the native menu changes nothing"
                );
                None
            }
        }
    });
    tx.as_ref().is_some_and(|tx| tx.send(index).is_ok())
}

/// The row asked for something the apply thread will never take: it shows
/// the settings' value again.
pub(crate) fn give_up(state: &RowState) {
    let (asked, _) = state.take();
    state.given(asked);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::plan;

    fn row(key: &str) -> plan::Row {
        *plan().rows.iter().find(|r| r.def.key == key).unwrap()
    }

    fn listing(key: &str, wanted: Pick, value: Option<f64>) -> Listing {
        let def = larp_game::settings::SETTINGS
            .iter()
            .find(|d| d.key == key)
            .unwrap();
        Listing {
            def,
            when: def.when,
            fixed_by: None,
            wanted,
            value,
            text: String::new(),
            default_text: String::new(),
            choices: def.choices.iter().map(|c| c.text.to_owned()).collect(),
            hidden: Vec::new(),
        }
    }

    /// A stand-in for `larp_hle::settings::set`: the file's value of one
    /// option, and every call.
    struct Settings {
        wanted: std::cell::Cell<Pick>,
        calls: std::cell::RefCell<Vec<Pick>>,
    }

    impl Settings {
        fn new(wanted: Pick) -> Settings {
            Settings {
                wanted: wanted.into(),
                calls: Vec::new().into(),
            }
        }

        /// The apply thread runs once for the row (it was queued).
        fn run(&self, state: &RowState, key: &'static str) {
            apply_one(state, key, |_, pick| {
                self.calls.borrow_mut().push(pick);
                self.wanted.set(pick);
                Ok(When::Now)
            });
        }
    }

    fn choice(key: &str, text: &str) -> usize {
        row(key)
            .def
            .choices
            .iter()
            .position(|c| c.text == text)
            .unwrap()
    }

    /// Review, finding 2: a switch saved Off, turned On and Off again before
    /// the apply thread ran: Off is the last asked and the one saved.
    #[test]
    fn a_quick_reversal_is_saved_as_the_last_asked() {
        let r = row("motion_blur");
        let (off, on) = (choice("motion_blur", "off"), choice("motion_blur", "on"));
        let settings = Settings::new(Some(off));
        let state = RowState::new();
        state.current(&r, &listing("motion_blur", Some(off), Some(0.0)));

        let (shown, queue) = state.player(&r, 1.0);
        assert_eq!((shown.value, queue), (1.0, true));
        // The apply thread does not run yet: the settings still say Off.
        let (shown, queue) = state.player(&r, 0.0);
        assert_eq!((shown.value, queue), (0.0, false), "queued once");
        assert!(state.pending());
        // While pending the row shows its own latest, not the settings' Off ... On.
        assert_eq!(
            state
                .current(&r, &listing("motion_blur", Some(on), Some(1.0)))
                .value,
            0.0
        );
        settings.run(&state, "motion_blur");
        assert_eq!(*settings.calls.borrow(), [Some(off)]);
        assert_eq!(settings.wanted.get(), Some(off));
        assert!(!state.pending());
    }

    /// Review, finding 2: an uneven slider moves from the value it shows,
    /// not from the settings' value the apply thread has not changed yet.
    #[test]
    fn a_slider_moves_from_the_value_it_shows() {
        let r = row("draw_scale");
        let settings = Settings::new(None);
        let state = RowState::new();
        // Shows 100 (default stands for 1.0).
        assert_eq!(
            state
                .current(&r, &listing("draw_scale", None, Some(1.0)))
                .value,
            100.0
        );
        // One step right: the title writes 110, the row shows 125.
        let (shown, queue) = state.player(&r, 110.0);
        assert_eq!((shown.value, queue), (125.0, true));
        // Another step right before the apply thread ran: from 125 to 150.
        let (shown, _) = state.player(&r, 135.0);
        assert_eq!(shown.value, 150.0);
        settings.run(&state, "draw_scale");
        assert_eq!(
            *settings.calls.borrow(),
            [Some(choice("draw_scale", "150%"))]
        );
        // And back left from 150: 125.
        let (shown, queue) = state.player(&r, 140.0);
        assert_eq!((shown.value, queue), (125.0, true));
        settings.run(&state, "draw_scale");
        assert_eq!(settings.wanted.get(), Some(choice("draw_scale", "125%")));
    }

    /// Review note E: a drag writes many values in quick succession; the
    /// apply thread is asked once and gives the last.
    #[test]
    fn a_drag_is_given_to_the_settings_as_its_last_value() {
        let r = row("gamma");
        let settings = Settings::new(None);
        let state = RowState::new();
        state.current(&r, &listing("gamma", None, Some(15.0)));
        let mut queued = 0;
        for v in 16..=25 {
            let (shown, queue) = state.player(&r, f64::from(v));
            assert_eq!(shown.value, f64::from(v));
            queued += usize::from(queue);
        }
        assert_eq!(queued, 1);
        settings.run(&state, "gamma");
        assert_eq!(*settings.calls.borrow(), [Some(choice("gamma", "25"))]);
        // A value asked after the apply thread took the row queues it again.
        let (_, queue) = state.player(&r, 26.0);
        assert!(queue);
        settings.run(&state, "gamma");
        assert_eq!(settings.wanted.get(), Some(choice("gamma", "26")));
        assert!(!state.pending());
    }

    /// A value asked for while the apply thread is giving the one before
    /// (between its take and its answer) stays pending and queued.
    #[test]
    fn a_change_while_the_apply_thread_works_is_not_lost() {
        let r = row("motion_blur");
        let state = RowState::new();
        state.current(&r, &listing("motion_blur", Some(0), Some(0.0)));
        state.player(&r, 1.0);
        let mut queued_again = false;
        let answer = apply_one(&state, "motion_blur", |_, pick| {
            assert_eq!(pick, Some(1));
            // The player turns it off meanwhile.
            queued_again = state.player(&r, 0.0).1;
            Ok(When::Now)
        });
        assert!(answer.is_some() && queued_again);
        assert!(state.pending(), "the later change waits");
        let settings = Settings::new(Some(1));
        settings.run(&state, "motion_blur");
        assert_eq!(settings.wanted.get(), Some(0));
        assert!(!state.pending());
    }

    /// A restore asks for `default` the same way.
    #[test]
    fn a_restore_asks_for_default() {
        let r = row("water_quality");
        let state = RowState::new();
        state.current(&r, &listing("water_quality", Some(2), Some(2.0)));
        let (shown, queue) = state.choose(&r, None);
        assert!(queue);
        assert_eq!(
            shown.value,
            f64::from(r.values),
            "the stepper's Default entry"
        );
        let settings = Settings::new(Some(2));
        settings.run(&state, "water_quality");
        assert_eq!(settings.wanted.get(), None);
        assert!(!state.pending());
        // Without an apply thread the row gives up and shows the settings' value.
        state.choose(&r, Some(0));
        give_up(&state);
        assert!(!state.pending());
        assert_eq!(
            state
                .current(&r, &listing("water_quality", None, Some(2.0)))
                .value,
            f64::from(r.values)
        );
    }
}
