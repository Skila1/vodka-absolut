//! The texts of the tab: the title's text lookup is answered for the keys
//! of this crate, only where the title's own text blocks have none.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

/// The title's hash of a name: Jenkins' one-at-a-time over its lower-case
/// bytes (the text and layout keys of the menu are made so, e.g.
/// `default` for the plain tab layout).
pub const fn joaat(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// A text as the title reads one: UTF-8 ending in a zero byte, on one line,
/// never freed (the title may keep the pointer it was given). The same
/// text is given out once.
pub fn intern(text: &str) -> *const u8 {
    static ALL: Mutex<Option<HashMap<String, &'static [u8]>>> = Mutex::new(None);
    let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    if let Some(t) = all.get(text) {
        return t.as_ptr();
    }
    let mut bytes: Vec<u8> = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .into_bytes();
    bytes.push(0);
    let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    all.insert(text.to_owned(), leaked);
    leaked.as_ptr()
}

/// `text` cut to at most `max` bytes at a word, with `...` where it was cut.
pub fn fit(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub(3);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end]
        .rfind(' ')
        .filter(|&at| at > end / 2)
        .unwrap_or(end);
    format!("{}...", text[..cut].trim_end())
}

/// Our keys and their texts, fixed at the start; a text can be replaced.
pub struct Texts {
    keys: Box<[u32]>,
    texts: Box<[AtomicPtr<u8>]>,
    /// The title has a text of its own for the key: ours is never given.
    theirs: Box<[AtomicBool]>,
    /// A bit per `key & 1023`: most lookups are not ours and stop here.
    filter: [u64; 16],
}

impl Texts {
    /// The table for `keys` (each once), every text empty.
    pub fn new(mut keys: Vec<u32>) -> Texts {
        keys.sort_unstable();
        keys.dedup();
        let mut filter = [0u64; 16];
        for &k in &keys {
            filter[((k & 1023) >> 6) as usize] |= 1 << (k & 63);
        }
        let n = keys.len();
        Texts {
            keys: keys.into_boxed_slice(),
            texts: (0..n)
                .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                .collect(),
            theirs: (0..n).map(|_| AtomicBool::new(false)).collect(),
            filter,
        }
    }

    fn slot(&self, key: u32) -> Option<usize> {
        if self.filter[((key & 1023) >> 6) as usize] >> (key & 63) & 1 == 0 {
            return None;
        }
        self.keys.binary_search(&key).ok()
    }

    /// Gives `key` the text `text` (an [`intern`]ed one); nothing for a key
    /// not in the table.
    pub fn set(&self, key: u32, text: *const u8) {
        if let Some(i) = self.slot(key) {
            self.texts[i].store(text.cast_mut(), Ordering::Release);
        }
    }

    #[cfg(test)]
    pub fn get(&self, key: u32) -> Option<*const u8> {
        let p = self.texts[self.slot(key)?].load(Ordering::Acquire);
        (!p.is_null()).then_some(p.cast_const())
    }

    /// What the text lookup returns for `key` after the title's own lookup
    /// returned `found`: `found` unless it is a miss (null or `missing`,
    /// the title's empty string) for one of our keys with a text, which is
    /// then ours. A key the title has a text for is never answered again
    /// (the title's text block holding it may only not be loaded at times);
    /// the first time is returned as `true` for the log.
    pub fn answer(&self, found: *const u8, missing: *const u8, key: u32) -> (*const u8, bool) {
        let Some(i) = self.slot(key) else {
            return (found, false);
        };
        if !found.is_null() && found != missing {
            return (found, !self.theirs[i].swap(true, Ordering::AcqRel));
        }
        if self.theirs[i].load(Ordering::Acquire) {
            return (found, false);
        }
        let ours = self.texts[i].load(Ordering::Acquire);
        (
            if ours.is_null() {
                found
            } else {
                ours.cast_const()
            },
            false,
        )
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titles_hash() {
        // Keys of the title's menu that are hashes of a name.
        assert_eq!(joaat("default"), 0xE4DF_46D5);
        assert_eq!(joaat("on_off"), 0x471B_54F1);
        assert_eq!(joaat("ON_OFF"), joaat("on_off"));
        let m = larp_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|h| h.settings_menu)
        .unwrap();
        assert_eq!(m.keys.layout_default, joaat("default"));
        assert_eq!(m.keys.on_off, joaat("on_off"));
    }

    #[test]
    fn only_our_keys_and_only_on_a_miss() {
        let texts = Texts::new(vec![7, 1031, 42, 7]);
        assert_eq!(texts.len(), 3);
        let missing = c"".as_ptr().cast::<u8>();
        let theirs = c"theirs".as_ptr().cast::<u8>();
        let ours = intern("ours");
        texts.set(42, ours);
        texts.set(99, ours);
        assert_eq!(texts.get(99), None);
        // Not ours: whatever the title found, also nothing.
        assert_eq!(
            texts.answer(std::ptr::null(), missing, 99),
            (std::ptr::null(), false)
        );
        assert_eq!(texts.answer(theirs, missing, 99), (theirs, false));
        // Ours, a miss either way: our text.
        assert_eq!(texts.answer(std::ptr::null(), missing, 42), (ours, false));
        assert_eq!(texts.answer(missing, missing, 42), (ours, false));
        // Ours without a text yet: the miss stands.
        assert_eq!(texts.answer(missing, missing, 7), (missing, false));
        // The title has one: its own, said once, and ours never again.
        assert_eq!(texts.answer(theirs, missing, 42), (theirs, true));
        assert_eq!(texts.answer(theirs, missing, 42), (theirs, false));
        assert_eq!(texts.answer(missing, missing, 42), (missing, false));
        // 1031 shares 7's filter bit and is found by the search.
        texts.set(1031, ours);
        assert_eq!(texts.answer(std::ptr::null(), missing, 1031), (ours, false));
    }

    #[test]
    fn texts_are_one_line_and_given_once() {
        let a = intern("two\nlines");
        assert_eq!(a, intern("two\nlines"));
        // SAFETY: an interned text, zero-terminated and never freed.
        let s = unsafe { std::ffi::CStr::from_ptr(a.cast()) };
        assert_eq!(s.to_str().unwrap(), "two lines");
        assert_eq!(fit("short", 10), "short");
        let cut = fit("a few words that do not fit", 16);
        assert!(
            cut.len() <= 16 && cut.ends_with("...") && cut.starts_with("a few"),
            "{cut}"
        );
        assert!(fit(&"é".repeat(20), 9).len() <= 9);
    }
}
