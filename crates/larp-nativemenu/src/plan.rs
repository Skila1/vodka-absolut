//! Which of the layer's options become rows of the tab, of which kind, in
//! which section and under which text keys (pure: the option table alone).

use larp_game::settings::{Choice, Page, SETTINGS, Setting};

use crate::text::joaat;

/// The tab's id (also its name hash) and the text key of its heading.
pub const TAB: &str = "vodka_menu";
pub const TAB_HEADING: &str = "vodka_menu_heading";

/// What a row shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Widget {
    /// The title's on/off switch: options whose choices are exactly off and on.
    Toggle,
    /// A slider over a run of numbers ([`scale`]): the title's slider shows
    /// its value as the raw number, so it is the choice's own number (times
    /// 100 for a percentage, with `(%)` in the label), and the meter sits
    /// where that number lies between `min` and `max`. `step` is the
    /// smallest gap between two choices; a move goes to the next choice in
    /// its direction (`rows::pick`). `whole` when every number is whole.
    Slider {
        whole: bool,
        percent: bool,
        min: f64,
        max: f64,
        step: f64,
    },
    /// Every other option: its entries are `default` and then its choices,
    /// as F10 steps through them.
    Stepper,
}

/// A section of the tab: one per page of the F10 menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Picture,
    Untested,
}

impl Section {
    pub const ALL: [Section; 2] = [Section::Picture, Section::Untested];

    pub fn of(page: Page) -> Section {
        match page {
            Page::Picture => Section::Picture,
            Page::Untested => Section::Untested,
        }
    }

    /// Its heading's text key and the heading.
    pub fn key(self) -> u32 {
        joaat(match self {
            Section::Picture => "vodka_menu_picture",
            Section::Untested => "vodka_menu_untested",
        })
    }

    pub fn heading(self) -> &'static str {
        match self {
            Section::Picture => "Picture",
            Section::Untested => "Untested",
        }
    }

    /// The title sorts sections by priority, high first, and not stably.
    pub fn priority(self) -> u32 {
        match self {
            Section::Picture => 2,
            Section::Untested => 1,
        }
    }
}

/// One row: the option, its kind, its section and its keys.
#[derive(Debug, Clone, Copy)]
pub struct Row {
    pub def: &'static Setting,
    pub widget: Widget,
    pub section: Section,
    /// Its place in its section: distinct, high first (the title's sort is
    /// not stable).
    pub priority: u32,
    pub label: u32,
    pub about: u32,
    /// A stepper's entries' text keys are `values + n` (`n` 0 for
    /// `default`, then the choices), when its entries are shown by name.
    pub values: u32,
}

impl Row {
    /// The stepper's entries: `default` and the choices.
    pub fn entries(&self) -> usize {
        self.def.choices.len() + 1
    }
}

/// Why an option is not a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// Given at the launch alone (the output size).
    AtLaunch,
    /// Kept in the file only, as in F10.
    IniOnly,
}

/// Every option, as a row or left out, in the table's order.
pub struct Plan {
    pub rows: Vec<Row>,
    pub left_out: Vec<(&'static Setting, LeftOut)>,
}

fn is_switch(choices: &[Choice]) -> bool {
    matches!(choices, [off, on] if off.text == "off" && off.value == 0.0 && on.text == "on" && on.value == 1.0)
}

/// The fewest choices a slider is made for: fewer read as well one by one.
pub const SLIDER_FROM: usize = 4;

/// The number a choice's text says, in the unit the text uses: its number
/// (`off` for 0), or a percentage (`20%` for 0.2) as `(20, true)`; `None`
/// when the text is a word or does not say the choice's own number.
fn number_of(c: &Choice) -> Option<(f64, bool)> {
    if c.text == "off" && c.value == 0.0 {
        return Some((0.0, false));
    }
    if let Some(pct) = c.text.strip_suffix('%') {
        let n = pct.parse::<f64>().ok()?;
        return ((n / 100.0 - c.value).abs() < 1e-9).then_some((n, true));
    }
    let n = c.text.parse::<f64>().ok()?;
    ((n - c.value).abs() < 1e-9).then_some((n, false))
}

/// The choices as a scale, when they are one: [`SLIDER_FROM`] choices or
/// more, each text the choice's own number (all percentages or none), in
/// strictly rising order, none below zero. Evenly spaced or not: the slider
/// shows each choice's real number where it lies. The numbers as shown, and
/// whether they are percentages.
///
/// None below zero: the title's slider draws its meter wrong for a range
/// that starts below zero (live check P-1, 2026-12-12: Vehicle detail bias
/// -1..1 and Texture level bias -2..1 at 0 drew the handle at the left end
/// and an empty bar; the number was right). How its meter fills was not
/// found in the title (the prefab binds the meter's `Minimum`, `Maximum`
/// and `Value` to the row's; the meter's own code was not read), so such
/// an option stays a stepper by name.
pub fn scale(choices: &[Choice]) -> Option<(Vec<f64>, bool)> {
    if choices.len() < SLIDER_FROM {
        return None;
    }
    let numbers: Vec<(f64, bool)> = choices.iter().map(number_of).collect::<Option<_>>()?;
    let percent = numbers.iter().any(|n| n.1);
    // `off` (0) counts as a percentage of 0 among percentages.
    if numbers.iter().any(|n| n.1 != percent && n.0 != 0.0) {
        return None;
    }
    let shown: Vec<f64> = numbers.iter().map(|n| n.0).collect();
    (shown[0] >= 0.0 && shown.windows(2).all(|w| w[1] > w[0])).then_some((shown, percent))
}

/// The kind of row an option gets.
pub fn widget(def: &Setting) -> Widget {
    if is_switch(def.choices) {
        return Widget::Toggle;
    }
    match scale(def.choices) {
        Some((shown, percent)) => Widget::Slider {
            whole: shown.iter().all(|v| v.fract() == 0.0),
            percent,
            min: shown[0],
            max: shown[shown.len() - 1],
            step: shown
                .windows(2)
                .map(|w| w[1] - w[0])
                .fold(f64::INFINITY, f64::min),
        },
        None => Widget::Stepper,
    }
}

/// The text keys of an option's row.
pub fn label_key(def: &Setting) -> u32 {
    joaat(&format!("vodka_menu_{}", def.key))
}

pub fn about_key(def: &Setting) -> u32 {
    joaat(&format!("vodka_menu_{}_about", def.key))
}

/// The first of a stepper's 64 entry keys: within 0x4000_0000..0x8000_0000,
/// so the row's value (an i32) holds it.
pub fn values_key(def: &Setting) -> u32 {
    (joaat(&format!("vodka_menu_{}_values", def.key)) & 0x3FFF_FFC0) | 0x4000_0000
}

/// The plan of the whole table.
pub fn plan() -> Plan {
    let mut rows = Vec::new();
    let mut left_out = Vec::new();
    for def in SETTINGS {
        let why = if def.at_launch() {
            Some(LeftOut::AtLaunch)
        } else if def.ini_only() {
            Some(LeftOut::IniOnly)
        } else {
            None
        };
        match why {
            Some(why) => left_out.push((def, why)),
            None => rows.push(Row {
                def,
                widget: widget(def),
                section: Section::of(def.page),
                priority: 0,
                label: label_key(def),
                about: about_key(def),
                values: values_key(def),
            }),
        }
    }
    for section in Section::ALL {
        let n = rows.iter().filter(|r| r.section == section).count() as u32;
        for (k, r) in rows.iter_mut().filter(|r| r.section == section).enumerate() {
            r.priority = n - k as u32;
        }
    }
    Plan { rows, left_out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::When;

    fn count(plan: &Plan, f: impl Fn(&Row) -> bool) -> usize {
        plan.rows.iter().filter(|r| f(r)).count()
    }

    #[test]
    fn every_option_is_a_row_or_left_out_for_a_reason() {
        let plan = plan();
        assert_eq!(SETTINGS.len(), 113);
        assert_eq!(plan.rows.len() + plan.left_out.len(), SETTINGS.len());
        assert_eq!(plan.rows.len(), 111);
        let left: Vec<(&str, LeftOut)> = plan.left_out.iter().map(|(d, w)| (d.key, *w)).collect();
        assert_eq!(
            left,
            [
                ("resolution", LeftOut::AtLaunch),
                ("frame_warp", LeftOut::IniOnly),
            ]
        );
        assert_eq!(count(&plan, |r| r.section == Section::Picture), 30);
        // The options that take effect at the next start are rows, as in F10.
        for key in [
            "hdr",
            "depth_of_field",
            "vignette",
            "aim_vignette",
            "dark_edges",
            "heat_haze",
        ] {
            let r = plan.rows.iter().find(|r| r.def.key == key).expect(key);
            assert!(
                matches!(r.def.when, When::Start(_)) && r.widget == Widget::Toggle,
                "{key}"
            );
        }
        // Since 0.7.0 reflection quality waits for the next start too.
        let r = plan
            .rows
            .iter()
            .find(|r| r.def.key == "reflection_quality")
            .unwrap();
        assert!(matches!(r.def.when, When::Start(_)) && r.widget == Widget::Stepper);
        assert_eq!(count(&plan, |r| r.section == Section::Untested), 81);
        // The texts a build of the menu makes: the heading, two sections, a
        // label and a description per row, a name per stepper entry.
        let entries: usize = plan
            .rows
            .iter()
            .filter(|r| r.widget == Widget::Stepper)
            .map(Row::entries)
            .sum();
        assert_eq!(3 + 2 * plan.rows.len() + entries, 483);
    }

    #[test]
    fn the_kinds_of_row() {
        let plan = plan();
        let toggles: Vec<&str> = plan
            .rows
            .iter()
            .filter(|r| r.widget == Widget::Toggle)
            .map(|r| r.def.key)
            .collect();
        assert_eq!(toggles.len(), 22);
        for key in [
            "ray_reconstruction",
            "first_person",
            "motion_blur",
            "async_compute_enabled",
            "vrs_enabled",
            "map_msaa",
        ] {
            assert!(toggles.contains(&key), "{key}");
        }
        // Sliders by the rule: four choices or more, each its own number (or
        // percentage), rising; evenly spaced or not.
        let sliders: Vec<&str> = plan
            .rows
            .iter()
            .filter(|r| matches!(r.widget, Widget::Slider { .. }))
            .map(|r| r.def.key)
            .collect();
        for key in [
            "frame_rate",
            "upscaler_sharpening",
            "draw_scale",
            "crowd_density",
            "traffic_density",
            "motion_blur_limit",
            "motion_blur_scale",
            "gamma",
            "sync_interval",
            "lod_scale",
            "tex_lod_scale_slod4",
            "water_reflection_res_x",
            // 0.7.0's: whole degrees 70..120, and 75%..200%.
            "first_person_fov",
            "panel_scale",
        ] {
            assert!(sliders.contains(&key), "{key}");
        }
        assert_eq!(sliders.len(), 38, "{sliders:?}");
        let widget = |key: &str| plan.rows.iter().find(|r| r.def.key == key).unwrap().widget;
        assert_eq!(
            widget("draw_scale"),
            Widget::Slider {
                whole: true,
                percent: true,
                min: 20.0,
                max: 150.0,
                step: 10.0
            }
        );
        assert_eq!(
            widget("gamma"),
            Widget::Slider {
                whole: true,
                percent: false,
                min: 0.0,
                max: 30.0,
                step: 1.0
            }
        );
        let Widget::Slider {
            whole,
            percent,
            min,
            max,
            step,
        } = widget("upscaler_sharpening")
        else {
            panic!()
        };
        assert!(!whole && !percent && (min, max) == (0.0, 1.0) && (step - 0.1).abs() < 1e-9);
        assert_eq!(
            widget("motion_blur_scale"),
            Widget::Slider {
                whole: false,
                percent: false,
                min: 0.25,
                max: 2.0,
                step: 0.25
            }
        );
        assert_eq!(
            widget("first_person_fov"),
            Widget::Slider {
                whole: true,
                percent: false,
                min: 70.0,
                max: 120.0,
                step: 1.0
            }
        );
        assert_eq!(
            widget("panel_scale"),
            Widget::Slider {
                whole: true,
                percent: true,
                min: 75.0,
                max: 200.0,
                step: 25.0
            }
        );
        assert_eq!(count(&plan, |r| r.widget == Widget::Stepper), 111 - 22 - 38);
        // Not switches although two-valued: their words are not off and on.
        assert_eq!(widget("display_mode"), Widget::Stepper);
        // Words, fractions as text, or fewer than four: steppers.
        for key in [
            "water_quality",
            "upscaler_mode",
            "scaling_mode",
            "taa",
            "desired_fps",
            "reflex",
            // A scale below zero (the title's meter draws it wrong).
            "vehicle_lod_bias",
            "manual_mip_bias",
        ] {
            assert_eq!(widget(key), Widget::Stepper, "{key}");
        }
    }

    #[test]
    fn the_scale_rule() {
        use larp_game::settings::Choice;
        let c = |text: &'static str, value: f64| Choice { text, value };
        assert_eq!(
            scale(&[c("off", 0.0), c("25%", 0.25), c("50%", 0.5), c("100%", 1.0)]),
            Some((vec![0.0, 25.0, 50.0, 100.0], true))
        );
        // Three are too few; a word, a text not its own number, a fall, a mix: none.
        assert_eq!(scale(&[c("1", 1.0), c("2", 2.0), c("3", 3.0)]), None);
        assert_eq!(
            scale(&[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("max", 4.0)]),
            None
        );
        assert_eq!(
            scale(&[c("1", 1.0), c("2", 2.0), c("3", 3.0), c("5", 4.0)]),
            None
        );
        assert_eq!(
            scale(&[c("1", 1.0), c("3", 3.0), c("2", 2.0), c("4", 4.0)]),
            None
        );
        assert_eq!(
            scale(&[c("1", 1.0), c("2", 2.0), c("300%", 3.0), c("4", 4.0)]),
            None
        );
        assert_eq!(
            scale(&[c("1", 1.0), c("2", 2.0), c("4", 4.0), c("8", 8.0)]),
            Some((vec![1.0, 2.0, 4.0, 8.0], false))
        );
        // Below zero: none (the title's meter draws such a range wrong).
        assert_eq!(
            scale(&[c("-1", -1.0), c("0", 0.0), c("0.5", 0.5), c("1", 1.0)]),
            None
        );
        assert_eq!(
            scale(&[c("0", 0.0), c("0.5", 0.5), c("1", 1.0), c("2", 2.0)]),
            Some((vec![0.0, 0.5, 1.0, 2.0], false))
        );
    }

    #[test]
    fn keys_and_priorities_are_distinct() {
        let plan = plan();
        let mut keys = vec![
            joaat(TAB),
            joaat(TAB_HEADING),
            Section::Picture.key(),
            Section::Untested.key(),
        ];
        for r in &plan.rows {
            keys.push(r.label);
            keys.push(r.about);
            if r.widget == Widget::Stepper {
                assert!(r.entries() <= 64, "{}", r.def.key);
                assert!(r.values >= 0x4000_0000 && r.values < 0x8000_0000 - 64);
                keys.extend((0..r.entries() as u32).map(|n| r.values + n));
            }
        }
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "a text key is used twice");
        for section in Section::ALL {
            let mut p: Vec<u32> = plan
                .rows
                .iter()
                .filter(|r| r.section == section)
                .map(|r| r.priority)
                .collect();
            let len = p.len() as u32;
            assert!(
                p.windows(2).all(|w| w[0] > w[1]),
                "high first in the table's order"
            );
            p.sort_unstable();
            assert_eq!(p, (1..=len).collect::<Vec<_>>());
        }
    }
}
