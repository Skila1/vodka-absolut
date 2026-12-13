//! A row object as the title's row classes lay one out, the numbers it
//! shows for an option, the option's choice a number the player set stands
//! for, and the row's texts (no title memory: a row object is ours).

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use larp_game::hooks::{MenuKeys, MenuLayout};
use larp_game::settings::When;
use larp_hle::settings::Listing;

use crate::plan::{Row, Section, Widget};

/// The title's row class an object is: of a switch (u8 values), of a whole
/// number (i32) or of a float (f32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Switch,
    Whole,
    Float,
}

impl Class {
    pub fn of(widget: Widget) -> Class {
        match widget {
            Widget::Toggle => Class::Switch,
            Widget::Slider { whole: false, .. } => Class::Float,
            Widget::Slider { whole: true, .. } | Widget::Stepper => Class::Whole,
        }
    }

    /// The bytes of one of its six numbers.
    fn width(self) -> usize {
        match self {
            Class::Switch => 1,
            Class::Whole | Class::Float => 4,
        }
    }
}

/// The numbers a row shows: `Value`, `Minimum`, `Maximum` and `Step`
/// (`Index` and `RangeSize` follow from them).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

impl Shown {
    /// `Index` and `RangeSize` as the title's rows have them (the stepper's
    /// "n / m" counter): the value's distance from the minimum, and the
    /// range up to the larger of the maximum and the value.
    pub fn index(&self) -> f64 {
        self.value - self.min
    }

    pub fn range(&self) -> f64 {
        self.max.max(self.value) - self.min
    }
}

/// A stepper's value is the text key of its entry (`row.values + n`), which
/// the text lookup answers with the entry's name: the stepper item shows the
/// text of its value's key when the row has no value conversion.
fn base(row: &Row) -> f64 {
    f64::from(row.values)
}

/// The most bytes an entry's name has on the row: a longer one wraps to a
/// second line and makes the row taller (seen with "Default (DLSS where the
/// card has it, else FSR)").
pub const MOST_ENTRY: usize = 24;

/// A slider's factor from a choice's number to the number it shows.
fn unit(row: &Row) -> f64 {
    match row.widget {
        Widget::Slider { percent: true, .. } => 100.0,
        _ => 1.0,
    }
}

/// The row's label: the option's, with the unit a slider's number is in
/// (the title's slider shows its number with no unit of its own).
pub fn label_text(row: &Row) -> String {
    match row.widget {
        Widget::Slider { percent: true, .. } => format!("{} (%)", row.def.label),
        _ => row.def.label.to_owned(),
    }
}

/// What row `row` shows for choice `pick` (`None`: `default`, which a
/// switch or a slider shows as the number it stands for, `value`).
pub fn shown_pick(row: &Row, pick: Option<usize>, value: Option<f64>) -> Shown {
    match row.widget {
        Widget::Toggle => {
            let v = pick
                .map(|i| row.def.choices[i].value)
                .or(value)
                .unwrap_or(0.0);
            Shown {
                value: if v >= 0.5 { 1.0 } else { 0.0 },
                min: 0.0,
                max: 1.0,
                step: 1.0,
            }
        }
        // The choice's own number, or the one `default` stands for (inside
        // the slider's range; the description says the exact one).
        Widget::Slider { min, max, step, .. } => {
            let v = pick
                .map(|i| row.def.choices[i].value)
                .or(value)
                .map_or(min, |v| v * unit(row))
                .clamp(min, max);
            Shown {
                value: v,
                min,
                max,
                step,
            }
        }
        Widget::Stepper => {
            let base = base(row);
            Shown {
                value: base + pick.map_or(0.0, |i| (i + 1) as f64),
                min: base,
                max: base + row.def.choices.len() as f64,
                step: 1.0,
            }
        }
    }
}

/// What row `row` shows for option `l` as it stands.
pub fn shown(row: &Row, l: &Listing) -> Shown {
    shown_pick(row, l.wanted, l.value)
}

/// The choice (`Some(None)`: `default`) a value the player gave row `row`
/// stands for, the row having shown `before`; `None` if it stands for none.
/// A slider moves to the next choice in the direction it was moved (its
/// choices need not be evenly spaced), and stays where it was moved to
/// a choice's own number.
pub fn pick(row: &Row, value: f64, before: f64) -> Option<Option<usize>> {
    if !value.is_finite() {
        return None;
    }
    match row.widget {
        Widget::Toggle => {
            let want = if value != 0.0 { 1.0 } else { 0.0 };
            row.def
                .choices
                .iter()
                .position(|c| c.value == want)
                .map(Some)
        }
        Widget::Slider { .. } => {
            let shown: Vec<f64> = row
                .def
                .choices
                .iter()
                .map(|c| c.value * unit(row))
                .collect();
            let near = |a: f64, b: f64| (a - b).abs() <= 1e-4 * (1.0 + b.abs());
            let i = if let Some(i) = shown.iter().position(|&v| near(v, value)) {
                i
            } else if value > before {
                shown
                    .iter()
                    .position(|&v| v > before && !near(v, before))
                    .unwrap_or(shown.len() - 1)
            } else {
                shown
                    .iter()
                    .rposition(|&v| v < before && !near(v, before))
                    .unwrap_or(0)
            };
            Some(Some(i))
        }
        Widget::Stepper => {
            let n = (value - base(row)).round();
            (0.0..=row.def.choices.len() as f64)
                .contains(&n)
                .then(|| (n as usize).checked_sub(1))
        }
    }
}

/// A row object's memory: ours, but read and written by the title's threads
/// too (its two-way write of `Value`, its pushes, its reads of every field),
/// at times no lock of ours orders. So no reference to it is ever made: each
/// field is read and written alone, at its own width, as one atomic access
/// (two of a field's bytes never come from different writes).
#[derive(Debug, Clone, Copy)]
pub struct Obj {
    at: usize,
    len: usize,
}

impl Obj {
    /// The object at `at`, `len` bytes.
    ///
    /// # Safety
    /// `at .. at + len` is memory of ours, 8-aligned, that lives as long as
    /// the process (or, in a test, as long as the `Obj` is used).
    pub unsafe fn new(at: usize, len: usize) -> Obj {
        debug_assert!(at.is_multiple_of(8));
        Obj { at, len }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// The field `off` of `width` bytes, if inside the object.
    fn field(&self, off: usize, width: usize) -> Option<usize> {
        (off + width <= self.len).then_some(self.at + off)
    }

    pub fn put8(&self, off: usize, v: u8) {
        if let Some(p) = self.field(off, 1) {
            // SAFETY: inside the object (`new`).
            unsafe { AtomicU8::from_ptr(p as *mut u8) }.store(v, Ordering::Relaxed);
        }
    }

    pub fn put32(&self, off: usize, v: u32) {
        match self.field(off, 4) {
            // SAFETY: inside the object (`new`), aligned for the store.
            Some(p) if p.is_multiple_of(4) => {
                unsafe { AtomicU32::from_ptr(p as *mut u32) }.store(v, Ordering::Relaxed)
            }
            Some(_) => v
                .to_le_bytes()
                .iter()
                .enumerate()
                .for_each(|(i, &b)| self.put8(off + i, b)),
            None => {}
        }
    }

    pub fn put64(&self, off: usize, v: u64) {
        match self.field(off, 8) {
            // SAFETY: inside the object (`new`), aligned for the store.
            Some(p) if p.is_multiple_of(8) => {
                unsafe { AtomicU64::from_ptr(p as *mut u64) }.store(v, Ordering::Relaxed)
            }
            Some(_) => v
                .to_le_bytes()
                .iter()
                .enumerate()
                .for_each(|(i, &b)| self.put8(off + i, b)),
            None => {}
        }
    }

    pub fn get8(&self, off: usize) -> u8 {
        // SAFETY: inside the object (`new`).
        self.field(off, 1).map_or(0, |p| {
            unsafe { AtomicU8::from_ptr(p as *mut u8) }.load(Ordering::Relaxed)
        })
    }

    pub fn get32(&self, off: usize) -> u32 {
        match self.field(off, 4) {
            // SAFETY: inside the object (`new`), aligned for the load.
            Some(p) if p.is_multiple_of(4) => {
                unsafe { AtomicU32::from_ptr(p as *mut u32) }.load(Ordering::Relaxed)
            }
            Some(_) => u32::from_le_bytes(std::array::from_fn(|i| self.get8(off + i))),
            None => 0,
        }
    }

    #[cfg(test)]
    pub fn get64(&self, off: usize) -> u64 {
        match self.field(off, 8) {
            // SAFETY: inside the object (`new`), aligned for the load.
            Some(p) if p.is_multiple_of(8) => {
                unsafe { AtomicU64::from_ptr(p as *mut u64) }.load(Ordering::Relaxed)
            }
            Some(_) => u64::from_le_bytes(std::array::from_fn(|i| self.get8(off + i))),
            None => 0,
        }
    }
}

/// The row object's start: everything but its numbers. `vtables` are the
/// copies of the class's vtable and of the two sub-objects'.
pub fn init(obj: Obj, l: &MenuLayout, k: &MenuKeys, row: &Row, vtables: [usize; 3]) {
    for off in (0..obj.len() / 8 * 8).step_by(8) {
        obj.put64(off, 0);
    }
    for off in obj.len() / 8 * 8..obj.len() {
        obj.put8(off, 0);
    }
    obj.put64(0, vtables[0] as u64);
    obj.put64(8, vtables[1] as u64);
    obj.put64(0x10, vtables[2] as u64);
    obj.put32(l.row_priority, row.priority);
    obj.put32(l.row_name, row.label);
    obj.put32(l.row_description, row.about);
    obj.put32(
        l.row_template,
        match row.widget {
            Widget::Toggle => k.toggle,
            Widget::Slider { .. } => k.slider,
            Widget::Stepper => k.stepper,
        },
    );
    obj.put8(l.row_state, 0);
    obj.put8(l.row_enabled, 1);
    obj.put8(l.row_can_restore, 0);
    obj.put32(
        l.row_converter,
        if row.widget == Widget::Toggle {
            k.on_off
        } else {
            0
        },
    );
    obj.put64(l.row_listener, (vtables[0] + l.listener_slots) as u64);
}

/// The bytes of one of a row's numbers, by its class.
pub fn bits(class: Class, v: f64) -> u32 {
    match class {
        Class::Switch => u32::from(v != 0.0),
        Class::Whole => v.round() as i64 as i32 as u32,
        Class::Float => (v as f32).to_bits(),
    }
}

fn from_bits(class: Class, b: u32) -> f64 {
    match class {
        Class::Switch => f64::from(b & 0xFF),
        Class::Whole => f64::from(b as i32),
        Class::Float => f64::from(f32::from_bits(b)),
    }
}

/// Where the six numbers lie, from `Value` on.
fn at(l: &MenuLayout, class: Class, n: usize) -> usize {
    l.row_value + n * class.width()
}

/// Writes all six numbers, each at its width.
pub fn write_numbers(obj: Obj, l: &MenuLayout, class: Class, s: Shown) {
    for (n, v) in [s.value, s.min, s.max, s.step, s.index(), s.range()]
        .into_iter()
        .enumerate()
    {
        match class {
            Class::Switch => obj.put8(at(l, class, n), bits(class, v) as u8),
            Class::Whole | Class::Float => obj.put32(at(l, class, n), bits(class, v)),
        }
    }
}

/// The `Value` a row object holds.
pub fn read_value(obj: Obj, l: &MenuLayout, class: Class) -> f64 {
    let b = match class {
        Class::Switch => u32::from(obj.get8(at(l, class, 0))),
        Class::Whole | Class::Float => obj.get32(at(l, class, 0)),
    };
    from_bits(class, b)
}

/// The three bound numbers a change sends to the widgets, in the order the
/// title's rows send them: (offset in the row, member key, the bytes).
pub fn bound(l: &MenuLayout, k: &MenuKeys, class: Class, s: Shown) -> [(usize, u32, u32); 3] {
    [
        (at(l, class, 0), k.value, bits(class, s.value)),
        (at(l, class, 4), k.index, bits(class, s.index())),
        (at(l, class, 5), k.range_size, bits(class, s.range())),
    ]
}

/// What `default` stands for, in words: the layer's own default, or the
/// game's value as its first apply showed it (a number where no choice
/// names it: the game can hold values its own menu does not offer).
pub fn default_words(l: &Listing) -> String {
    match layer_default(l) {
        Some(ours) => ours.to_owned(),
        None => match l
            .default_text
            .strip_prefix("title (")
            .and_then(|t| t.strip_suffix(')'))
        {
            Some(v) => format!("game: {v}"),
            None => "the game's own".to_owned(),
        },
    }
}

/// The text of one of a stepper's entries: `default` (0), then the choices
/// as F10 words them; at most [`MOST_ENTRY`] bytes (`Default` alone where
/// what it stands for does not fit: the description says it).
pub fn entry_text(l: &Listing, n: usize) -> String {
    if n == 0 {
        let full = format!("Default ({})", default_words(l));
        return if full.len() <= MOST_ENTRY {
            full
        } else {
            "Default".to_owned()
        };
    }
    let text = l.choices.get(n - 1).cloned().unwrap_or_default();
    let text = if l.hidden.contains(&(n - 1)) {
        format!("{text} (not available)")
    } else {
        text
    };
    crate::text::fit(&text, MOST_ENTRY)
}

/// The layer's own default of an option, in words; `None` where `default`
/// leaves the option to the game. The table words the first-person FOV's
/// `default` "game": the camera is left alone, no number of ours.
fn layer_default(l: &Listing) -> Option<&'static str> {
    l.def.target.layer_default().filter(|&t| t != "game")
}

/// A choice of the option's own whose name says "default" too (the
/// upscaler's "Game Default (TAAU)", F10's word for its `off`): a sentence
/// that it is not `default`, so the two are not read as one.
fn named_default(l: &Listing) -> Option<String> {
    l.choices
        .iter()
        .find(|c| c.to_ascii_lowercase().contains("default"))
        .map(|named| format!(" {named} is a separate entry."))
}

/// What `default` stands for, as a sentence of the description (with
/// [`named_default`]). A slider whose `default` stands for no number known
/// here shows its lowest number there.
fn default_sentence(row: &Row, l: &Listing) -> String {
    let mut t = match layer_default(l) {
        Some(ours) => format!("Default: {ours}."),
        None => match default_words(l).strip_prefix("game: ") {
            Some(v) => format!("Default: the game's own value, {v}."),
            None => "Default: the game's own value.".to_owned(),
        },
    };
    t.push_str(&named_default(l).unwrap_or_default());
    if matches!(row.widget, Widget::Slider { .. }) && default_words(l) == "the game's own" {
        t.push_str(" At default the slider shows its lowest number.");
    }
    t
}

/// The words of an option's own description (F10's) that say when a change
/// of it takes effect, and what a row's description has in their place: a
/// row says that once, for this run ([`when_sentence`]), so its copy of the
/// option's text leaves them out (else, for one, "... takes effect on
/// restart). Takes effect at once.").
const OWN_WHEN: &[(&str, &str)] = &[
    (" Switches live.", ""),
    ("; takes effect on restart)", ")"),
    (" draw calls live.", " draw calls."),
    (" density live (", " density ("),
];

/// The option's own description without the words of [`OWN_WHEN`].
pub fn own_about(def: &larp_game::settings::Setting) -> String {
    OWN_WHEN
        .iter()
        .fold(def.about.trim_end().to_owned(), |t, (when, instead)| {
            t.replace(when, instead)
        })
}

/// When a change of the option takes effect in this run: the one sentence
/// of a row's description that says it.
pub fn when_sentence(when: When) -> &'static str {
    match when {
        When::Now => "Takes effect at once.",
        When::Reset => "Takes effect at once; the game makes its renderer's resources again.",
        When::Start(_) => "Takes effect at the next start (the row shows the value saved for it).",
    }
}

/// The row's description: the option's own, when a change takes effect,
/// and what `default` stands for where the row cannot say it. Nothing in
/// it follows the row's value: the title reads a row's description again
/// only when the row gets the focus again, so a text that changed with
/// the value would show the old one after a change.
pub fn about_text(row: &Row, l: &Listing) -> String {
    let mut t = own_about(l.def);
    t.push(' ');
    t.push_str(when_sentence(l.when));
    if row.section == Section::Untested {
        t.push_str(" Untested: read by the game, its effect on this PC is not known.");
    }
    match row.widget {
        // A switch or a slider shows the number `default` stands for and
        // has no entry for it.
        Widget::Toggle | Widget::Slider { .. } => {
            t.push_str(&format!(
                " {} F10 sets it back to default.",
                default_sentence(row, l)
            ));
        }
        // The entry's name says `Default` alone: what it stands for.
        Widget::Stepper if entry_text(l, 0) == "Default" => {
            t.push(' ');
            t.push_str(&default_sentence(row, l));
        }
        Widget::Stepper => t.push_str(&named_default(l).unwrap_or_default()),
    }
    crate::text::fit(&t, 400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::table;
    use crate::plan::plan;

    fn row(key: &str) -> Row {
        *plan().rows.iter().find(|r| r.def.key == key).unwrap()
    }

    /// A row object of `len` bytes filled with `fill`, 16-aligned as ours are.
    pub(crate) fn object(len: usize, fill: u8) -> (Vec<u128>, Obj) {
        let mut mem = vec![u128::from_le_bytes([fill; 16]); len.div_ceil(16)];
        // SAFETY: `mem` is returned with it and outlives its use in a test.
        let obj = unsafe { Obj::new(mem.as_mut_ptr() as usize, len) };
        (mem, obj)
    }

    fn listing(key: &str, wanted: Option<usize>, value: Option<f64>) -> Listing {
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
            default_text: match def.target.layer_default() {
                Some(t) => format!("default ({t})"),
                None => value.map_or("title".to_owned(), |v| format!("title ({v})")),
            },
            choices: def.choices.iter().map(|c| c.text.to_owned()).collect(),
            hidden: Vec::new(),
        }
    }

    #[test]
    fn a_row_object_as_the_titles_classes_lay_it_out() {
        let m = table();
        let (l, k) = (&m.layout, &m.keys);
        let vt = [0x1000, 0x2000, 0x3000];
        for (key, template, converter, class) in [
            ("ray_reconstruction", k.toggle, k.on_off, Class::Switch),
            ("gamma", k.slider, 0, Class::Whole),
            ("upscaler_sharpening", k.slider, 0, Class::Float),
            ("water_quality", k.stepper, 0, Class::Whole),
        ] {
            let r = row(key);
            assert_eq!(Class::of(r.widget), class, "{key}");
            let (_mem, obj) = object(l.row_size_number, 0xAA);
            init(obj, l, k, &r, vt);
            let u32_at = |at: usize| obj.get32(at);
            let u64_at = |at: usize| obj.get64(at) as usize;
            assert_eq!(
                (u64_at(0), u64_at(8), u64_at(0x10)),
                (0x1000, 0x2000, 0x3000)
            );
            assert_eq!(u64_at(l.row_listener), 0x1000 + l.listener_slots);
            assert_eq!(
                (
                    u32_at(l.row_priority),
                    u32_at(l.row_name),
                    u32_at(l.row_description)
                ),
                (r.priority, r.label, r.about)
            );
            assert_eq!(
                (u32_at(l.row_template), u32_at(l.row_converter)),
                (template, converter),
                "{key}"
            );
            assert_eq!(
                (
                    obj.get8(l.row_state),
                    obj.get8(l.row_enabled),
                    obj.get8(l.row_can_restore)
                ),
                (0, 1, 0)
            );
            // The title's setting id and the node stay 0: the row is no setting of its block.
            assert!((0x24..0x34).chain(0x40..0x58).all(|at| obj.get8(at) == 0));
        }
    }

    #[test]
    fn the_numbers_of_each_kind() {
        let m = table();
        let l = &m.layout;
        // A switch: six bytes.
        let r = row("ray_reconstruction");
        let s = shown(&r, &listing("ray_reconstruction", Some(1), Some(1.0)));
        let (_mem, obj) = object(l.row_size_number, 0);
        write_numbers(obj, l, Class::Switch, s);
        let six: Vec<u8> = (0..6).map(|i| obj.get8(l.row_value + i)).collect();
        assert_eq!(six, [1, 0, 1, 1, 1, 1]);
        assert_eq!(obj.get8(l.row_value + 6), 0, "nothing past the six");
        assert_eq!(read_value(obj, l, Class::Switch), 1.0);
        // default shows what it stands for: the layer's off.
        let s = shown(&r, &listing("ray_reconstruction", None, Some(0.0)));
        assert_eq!(s.value, 0.0);

        // A float slider, snapped to its step.
        let r = row("upscaler_sharpening");
        let s = shown(&r, &listing("upscaler_sharpening", None, Some(0.2)));
        assert!((s.value - 0.2).abs() < 1e-9 && (s.min, s.max) == (0.0, 1.0));
        write_numbers(obj, l, Class::Float, s);
        assert!((read_value(obj, l, Class::Float) - 0.2).abs() < 1e-6);
        // Read back, the same bytes (what the open menu's update compares).
        let back = read_value(obj, l, Class::Float);
        assert_ne!(back, s.value);
        assert_eq!(bits(Class::Float, back), bits(Class::Float, s.value));
        assert_eq!(pick(&r, 0.30000001, 0.2), Some(Some(3)));
        assert_eq!(pick(&r, 0.0, 0.1), Some(Some(0)), "off");

        // A whole-number slider.
        let r = row("gamma");
        let s = shown(&r, &listing("gamma", None, Some(15.0)));
        assert_eq!((s.value, s.min, s.max, s.step), (15.0, 0.0, 30.0, 1.0));
        assert_eq!(pick(&r, 22.0, 21.0), Some(Some(22)));

        // A stepper: default, then the choices, each by its entry's text key.
        let r = row("water_quality");
        let key = f64::from(r.values);
        let s = shown(&r, &listing("water_quality", Some(2), None));
        assert_eq!(
            (s.value, s.min, s.max, s.index(), s.range()),
            (key + 3.0, key, key + 4.0, 3.0, 4.0)
        );
        assert_eq!(pick(&r, key, 0.0), Some(None));
        assert_eq!(pick(&r, key + 4.0, 0.0), Some(Some(3)));
        assert_eq!(pick(&r, key + 5.0, 0.0), None);
        assert_eq!(pick(&r, 0.0, 0.0), None, "a number, not one of its keys");
        assert_eq!(pick(&r, f64::NAN, 0.0), None);
        let s = shown(&r, &listing("water_quality", None, None));
        assert_eq!((s.value, s.min, s.max), (key, key, key + 4.0));
        write_numbers(obj, l, Class::Whole, s);
        assert_eq!(read_value(obj, l, Class::Whole), key);
        assert_eq!(pick(&r, key + 1.0, 0.0), Some(Some(0)));
        let b = bound(l, &m.keys, Class::Whole, s);
        assert_eq!(
            b.map(|x| x.1),
            [m.keys.value, m.keys.index, m.keys.range_size]
        );
        assert_eq!(
            b.map(|x| x.0),
            [l.row_value, l.row_value + 16, l.row_value + 20]
        );
        assert_eq!((b[1].2, b[2].2), (0, 4));

        // A toggle's player value: on and off are the option's own choices.
        let r = row("motion_blur");
        assert_eq!(pick(&r, 1.0, 0.0), Some(Some(1)));
        assert_eq!(pick(&r, 0.0, 0.0), Some(Some(0)));
    }

    #[test]
    fn a_slider_over_uneven_choices_shows_their_own_numbers() {
        // Draw distance: 20% .. 100% by 10, then 125%, 150%.
        let r = row("draw_scale");
        assert_eq!(label_text(&r), "Draw distance scale (%)");
        let s = shown(&r, &listing("draw_scale", None, Some(1.0)));
        assert_eq!((s.value, s.min, s.max, s.step), (100.0, 20.0, 150.0, 10.0));
        assert_eq!(Class::of(r.widget), Class::Whole);
        // One step right of 100 goes to 125, one left of 125 back to 100.
        assert_eq!(pick(&r, 110.0, 100.0), Some(Some(9)));
        assert_eq!(r.def.choices[9].text, "125%");
        assert_eq!(pick(&r, 115.0, 125.0), Some(Some(8)));
        // Dragged onto a choice's own number: that choice.
        assert_eq!(pick(&r, 50.0, 100.0), Some(Some(3)));
        // At the ends nothing beyond.
        assert_eq!(pick(&r, 160.0, 150.0), Some(Some(10)));
        assert_eq!(pick(&r, 10.0, 20.0), Some(Some(0)));
        // A choice shows its real number.
        let s = shown_pick(&r, Some(9), None);
        assert_eq!(s.value, 125.0);
        // `default` standing for a number outside the range: at the end
        // (the description says the exact one).
        assert_eq!(
            shown(&r, &listing("draw_scale", None, Some(2.0))).value,
            150.0
        );
        // A float scale, unevenly spaced.
        let r = row("motion_blur_scale");
        assert_eq!(label_text(&r), "Motion blur scale");
        assert_eq!(Class::of(r.widget), Class::Float);
        assert_eq!(pick(&r, 1.25, 1.0), Some(Some(4)), "1 -> 1.5");
        assert_eq!(pick(&r, 1.25, 1.5), Some(Some(3)), "1.5 -> 1");
        // A title value between choices at default shows as it is.
        assert_eq!(
            shown(&r, &listing("motion_blur_scale", None, Some(1.2))).value,
            1.2
        );
    }

    #[test]
    fn the_texts_of_a_row() {
        let r = row("water_quality");
        let l = listing("water_quality", None, Some(2.0));
        assert_eq!(entry_text(&l, 0), "Default (game: 2)");
        assert_eq!(entry_text(&l, 3), "high");
        // A value the game holds that no choice names: its number.
        assert_eq!(
            entry_text(&listing("water_quality", None, Some(4.0)), 0),
            "Default (game: 4)"
        );
        let about = about_text(&r, &l);
        assert!(about.starts_with("Quality of water."), "{about}");
        assert!(
            about.contains("Untested") && !about.contains("Default:"),
            "{about}"
        );
        // A switch or a slider: what default stands for, whatever the value.
        let r = row("upscaler_sharpening");
        let at_default = about_text(&r, &listing("upscaler_sharpening", None, Some(0.2)));
        assert!(
            at_default.ends_with(" Default: 0.2. F10 sets it back to default."),
            "{at_default}"
        );
        let set = about_text(&r, &listing("upscaler_sharpening", Some(5), Some(0.5)));
        assert_eq!(set, at_default, "the same text before and after a change");
        // Off on the row; the file's `default` would be the game's on.
        let r = row("motion_blur");
        let mut l = listing("motion_blur", Some(0), Some(0.0));
        l.default_text = "title (on)".to_owned();
        let about = about_text(&r, &l);
        assert!(
            about.ends_with(" Default: the game's own value, on. F10 sets it back to default."),
            "{about}"
        );
        let mut l = listing("upscaler_mode", Some(0), None);
        l.hidden = vec![0];
        assert_eq!(entry_text(&l, 1), "native (not available)");
        assert_eq!(entry_text(&l, 0), "Default (performance)");
        // A default too long for the row: `Default`, and the description says it.
        let r = row("frame_generator");
        let l = listing("frame_generator", None, None);
        assert_eq!(entry_text(&l, 0), "Default");
        assert!(
            about_text(&r, &l).ends_with(" Default: DLSS where the card has it, else FSR."),
            "{}",
            about_text(&r, &l)
        );
        // The frame generator's own text no longer says "on restart" beside "at once".
        let r = row("frame_generator");
        let about = about_text(&r, &listing("frame_generator", None, None));
        assert!(
            !about.contains("restart") && about.contains("Takes effect at once."),
            "{about}"
        );
        assert!(
            about.contains("libxess_fg.dll + libxell.dll in xess\\ beside vodka.exe)."),
            "{about}"
        );
        // Every row's description fits, and every entry's name.
        for r in plan().rows {
            for value in [None, Some(0.333333), Some(16.0)] {
                let l = listing(r.def.key, None, value);
                assert!(about_text(&r, &l).len() <= 400, "{}", r.def.key);
                for n in 0..r.entries() {
                    let e = entry_text(&l, n);
                    assert!(!e.is_empty() && e.len() <= MOST_ENTRY, "{}: {e}", r.def.key);
                }
            }
        }
    }

    /// Review note B: no option's description says when a change takes
    /// effect but the one sentence of the row, in any run (all 113 options'
    /// own texts; every row with each `When`).
    #[test]
    fn a_description_says_when_once() {
        let words = |t: &str| -> Vec<String> {
            t.to_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let says_when = |t: &str| {
            let w = words(t);
            [
                "restart",
                "restarts",
                "live",
                "immediately",
                "instantly",
                "relaunch",
                "reboot",
            ]
            .iter()
            .any(|x| w.iter().any(|y| y == x))
                || ["takes effect", "next start", "at the start", "on start"]
                    .iter()
                    .any(|x| t.to_lowercase().contains(x))
        };
        assert_eq!(larp_game::settings::SETTINGS.len(), 113);
        for def in larp_game::settings::SETTINGS {
            let own = own_about(def);
            assert!(!says_when(&own), "{}: {own}", def.key);
            assert!(
                !own.contains("  ") && !own.contains(" )") && !own.contains(" ."),
                "{}: {own}",
                def.key
            );
        }
        let whens = [When::Now, When::Reset, When::Start("no hook")];
        for r in plan().rows {
            for when in whens {
                let mut l = listing(r.def.key, None, Some(1.0));
                l.when = when;
                let about = about_text(&r, &l);
                let ours: Vec<&str> = whens
                    .iter()
                    .map(|&w| when_sentence(w))
                    .filter(|s| about.contains(s))
                    .collect();
                assert_eq!(ours, [when_sentence(when)], "{}: {about}", r.def.key);
                assert!(
                    !says_when(&about.replace(when_sentence(when), "")),
                    "{}: {about}",
                    r.def.key
                );
            }
        }
    }

    /// Every row's description and entries with F10's own texts of the
    /// options (`larp_hle::settings::listed`, all of them): `default` is
    /// said once, never as a bare word of the table, and an entry whose own
    /// name says "default" (the upscaler's "Game Default (TAAU)") is said to
    /// be a separate one (live check of 2026-12-13: the Upscaler row mixed
    /// "Game Default (TAAU)" with "Default: DLSS where the card has it, else
    /// FSR").
    #[test]
    fn descriptions_with_the_menus_own_texts() {
        let path =
            std::env::temp_dir().join(format!("larp-nativemenu-texts-{}.ini", std::process::id()));
        let _ = std::fs::remove_file(&path);
        larp_hle::settings::load(path.clone());
        let listings = larp_hle::settings::listed();
        let rows = plan().rows;
        assert_eq!(listings.len(), rows.len());
        let mut named = Vec::new();
        for r in &rows {
            let l = listings.iter().find(|l| l.def.key == r.def.key).unwrap();
            let about = about_text(r, l);
            assert!(about.len() <= 400, "{}: {about}", r.def.key);
            assert!(
                about.matches("Default:").count() <= 1,
                "{}: {about}",
                r.def.key
            );
            assert!(!about.contains("Default: game."), "{}: {about}", r.def.key);
            for n in 0..r.entries() {
                let e = entry_text(l, n);
                assert!(!e.is_empty() && e.len() <= MOST_ENTRY, "{}: {e}", r.def.key);
            }
            for c in l
                .choices
                .iter()
                .filter(|c| c.to_ascii_lowercase().contains("default"))
            {
                assert!(
                    about.contains(&format!("{c} is a separate entry.")),
                    "{}: {about}",
                    r.def.key
                );
                named.push(r.def.key);
            }
        }
        assert_eq!(named, ["upscaler"]);
        let about = |key: &str| {
            let r = rows.iter().find(|r| r.def.key == key).unwrap();
            about_text(r, listings.iter().find(|l| l.def.key == key).unwrap())
        };
        let upscaler = about("upscaler");
        assert!(
            upscaler.ends_with(
                " Default: DLSS where the card has it, else FSR. Game Default (TAAU) is a separate entry."
            ),
            "{upscaler}"
        );
        // The FOV's `default` leaves the camera alone: no number to show.
        let fov = about("first_person_fov");
        assert!(
            fov.ends_with(
                " Default: the game's own value. At default the slider shows its lowest number. F10 sets it back to default."
            ),
            "{fov}"
        );
        assert!(about("panel_scale").ends_with(" Default: 100%. F10 sets it back to default."));
        let _ = std::fs::remove_file(&path);
    }
}
