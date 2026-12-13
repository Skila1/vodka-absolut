//! The table compared with the image before anything of it is used, and
//! reads of the title's memory that fail instead of faulting.

use larp_game::hooks::SettingsMenu;

/// Bytes of an image by offset.
pub trait Image {
    /// Fills `out` from offset `rva`; false where the image has no such bytes.
    fn read(&self, rva: usize, out: &mut [u8]) -> bool;
}

fn u32_at(image: &impl Image, rva: usize) -> Option<u32> {
    let mut b = [0u8; 4];
    image.read(rva, &mut b).then(|| u32::from_le_bytes(b))
}

fn u64_at(image: &impl Image, rva: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    image.read(rva, &mut b).then(|| u64::from_le_bytes(b))
}

/// Whether the image is the one `m` was read in, as far as the native menu
/// uses it: each function's first instructions, each link's displacement,
/// each pin's bytes, the empty string, each row class vtable's slots
/// (addresses in the image mapped at `base`) and the two globals. The first
/// difference is returned.
pub fn check(m: &SettingsMenu, base: usize, image: &impl Image) -> Result<(), String> {
    let functions = [
        ("the text lookup", m.text_resolve),
        ("the tab list build", m.tab_list_build),
        ("the tab add", m.add_tab),
        ("the sections finish", m.sections_finish),
        ("the section get", m.section_get),
        ("the pointer array growth", m.array_grow),
        ("the presenter's update", m.presenter_update),
        ("the u8 push", m.push_u8),
        ("the u32 push", m.push_u32),
        ("the f32 push", m.push_f32),
        ("RESTORE DEFAULT", m.restore_default),
        ("RESTORE ALL", m.restore_all),
    ];
    for (name, f) in functions {
        let mut got = vec![0u8; f.entry.len()];
        if !image.read(f.rva, &mut got) || got != f.entry {
            return Err(format!(
                "{name} at title+{:#x} is not the code the table was read in",
                f.rva
            ));
        }
    }
    for l in m.links {
        let reached = u32_at(image, l.at - 4).map(|d| l.at.wrapping_add_signed(d as i32 as isize));
        if reached != Some(l.target) {
            return Err(format!(
                "{} (title+{:#x}) does not reach title+{:#x}",
                l.name, l.at, l.target
            ));
        }
    }
    for p in m.pins {
        let mut got = vec![0u8; p.bytes.len()];
        if !image.read(p.at, &mut got) || got != p.bytes {
            return Err(format!(
                "{} (title+{:#x}) is not the code the table was read in",
                p.name, p.at
            ));
        }
    }
    let mut zero = [0xFFu8];
    if !image.read(m.text_missing, &mut zero) || zero[0] != 0 {
        return Err(format!(
            "the text lookup's empty string at title+{:#x} is not empty",
            m.text_missing
        ));
    }
    let c = m.row_classes;
    for (name, vt) in [
        ("switch row", c.switch),
        ("whole-number row", c.whole),
        ("float row", c.float),
        ("row +0x08", c.sub_08),
        ("row +0x10", c.sub_10),
    ] {
        for (i, &slot) in vt.slots.iter().enumerate() {
            let got = u64_at(image, vt.rva + 8 * i).map(|a| (a as usize).wrapping_sub(base));
            if got != Some(slot) {
                return Err(format!(
                    "the {name} vtable at title+{:#x}: slot {i} is not title+{slot:#x}",
                    vt.rva
                ));
            }
        }
    }
    for (name, at) in [
        ("the menu's presenter", m.presenter),
        ("the binding system", m.bind_system),
    ] {
        if u64_at(image, at).is_none() {
            return Err(format!("{name} at title+{at:#x} is not in the image"));
        }
    }
    Ok(())
}

/// The image as it is mapped in this process at `base`.
pub struct Live {
    pub base: usize,
}

impl Image for Live {
    fn read(&self, rva: usize, out: &mut [u8]) -> bool {
        read_into(self.base.wrapping_add(rva), out)
    }
}

/// Copies `out.len()` bytes from `at` in this process; false (and nothing
/// faulted) where any of them cannot be read.
pub fn read_into(at: usize, out: &mut [u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if at < 0x1_0000 || out.is_empty() {
        return false;
    }
    let mut done = 0usize;
    // SAFETY: the kernel copies from our own address space and reports a
    // page it cannot read as a failure; `out` is ours and `out.len()` long.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            at as *const _,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut done,
        )
    };
    ok != 0 && done == out.len()
}

/// A plain value read from `at`, if every byte of it can be read.
pub fn peek<T: Copy + Default>(at: usize) -> Option<T> {
    let mut v = T::default();
    // SAFETY: `T` is a plain value (`Copy`, no padding in the types used:
    // integers and floats), viewed as its bytes to be filled.
    let bytes =
        unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    read_into(at, bytes).then_some(v)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// An image of the bytes the table says, at the offsets it says, and
    /// nothing else.
    pub struct Fake(pub BTreeMap<usize, u8>);

    impl Fake {
        pub fn put(&mut self, at: usize, bytes: &[u8]) {
            for (i, &b) in bytes.iter().enumerate() {
                self.0.insert(at + i, b);
            }
        }

        pub fn of(m: &SettingsMenu, base: usize) -> Fake {
            let mut f = Fake(BTreeMap::new());
            for e in [
                m.text_resolve,
                m.tab_list_build,
                m.add_tab,
                m.sections_finish,
                m.section_get,
                m.array_grow,
                m.presenter_update,
                m.push_u8,
                m.push_u32,
                m.push_f32,
                m.restore_default,
                m.restore_all,
            ] {
                f.put(e.rva, e.entry);
            }
            for l in m.links {
                let disp = (l.target as i64 - l.at as i64) as i32;
                f.put(l.at - 4, &disp.to_le_bytes());
            }
            for p in m.pins {
                f.put(p.at, p.bytes);
            }
            f.put(m.text_missing, &[0]);
            let c = m.row_classes;
            for vt in [c.switch, c.whole, c.float, c.sub_08, c.sub_10] {
                for (i, &slot) in vt.slots.iter().enumerate() {
                    f.put(vt.rva + 8 * i, &((base + slot) as u64).to_le_bytes());
                }
            }
            f.put(m.presenter, &[0; 8]);
            f.put(m.bind_system, &[0; 8]);
            f
        }
    }

    impl Image for Fake {
        fn read(&self, rva: usize, out: &mut [u8]) -> bool {
            for (i, b) in out.iter_mut().enumerate() {
                match self.0.get(&(rva + i)) {
                    Some(&v) => *b = v,
                    None => return false,
                }
            }
            true
        }
    }

    pub fn table() -> &'static SettingsMenu {
        larp_game::hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|h| h.settings_menu.as_ref())
            .unwrap()
    }

    #[test]
    fn the_table_against_a_fake_image() {
        let m = table();
        let base = 0x7FF6_0000_0000;
        let good = Fake::of(m, base);
        assert_eq!(check(m, base, &good), Ok(()));
        // Mapped elsewhere, every vtable slot is off.
        assert!(
            check(m, base + 0x1_0000, &good)
                .unwrap_err()
                .contains("vtable")
        );

        // One changed byte of each kind turns it off, naming the place.
        let mut f = Fake::of(m, base);
        f.put(m.sections_finish.rva + 2, &[0x90]);
        assert!(check(m, base, &f).unwrap_err().contains("sections finish"));
        let mut f = Fake::of(m, base);
        let l = m.links[3];
        f.put(l.at - 4, &0x1234i32.to_le_bytes());
        assert!(check(m, base, &f).unwrap_err().contains(l.name));
        let mut f = Fake::of(m, base);
        let p = m.pins[0];
        f.put(p.at + p.bytes.len() - 1, &[0x7F]);
        assert!(check(m, base, &f).unwrap_err().contains(p.name));
        let mut f = Fake::of(m, base);
        f.put(m.text_missing, b"x");
        assert!(check(m, base, &f).unwrap_err().contains("empty string"));
        let mut f = Fake::of(m, base);
        f.put(
            m.row_classes.float.rva + 8 * 9,
            &((base + 0x10) as u64).to_le_bytes(),
        );
        assert!(check(m, base, &f).unwrap_err().contains("float row vtable"));
        let mut f = Fake::of(m, base);
        f.0.remove(&(m.bind_system + 7));
        assert!(check(m, base, &f).unwrap_err().contains("binding system"));
    }

    #[test]
    fn reads_that_fail_instead_of_faulting() {
        let v: u64 = 0x1122_3344_5566_7788;
        assert_eq!(peek::<u64>(&raw const v as usize), Some(v));
        assert_eq!(peek::<u32>(0), None);
        assert_eq!(peek::<u32>(8), None);
        // An address no page is mapped at.
        assert_eq!(peek::<u32>(0x7FFF_FFFF_0000), None);
    }

    /// The table against the executable named by `LARP_TITLE_EXE` (the
    /// file as shipped: its sections at their offsets, the vtables' slots
    /// at its preferred base); skipped without it.
    #[test]
    fn the_table_against_the_title_executable() {
        let Some(path) = std::env::var_os("LARP_TITLE_EXE") else {
            eprintln!("LARP_TITLE_EXE is not set: the table is not compared with an executable");
            return;
        };
        let data = std::fs::read(&path).expect("LARP_TITLE_EXE is readable");
        let hash = blake3::hash(&data).to_hex().to_string();
        assert_eq!(
            hash,
            larp_game::hooks::hooks(&hash)
                .map(|h| h.blake3)
                .unwrap_or_default(),
            "the build of the table"
        );
        let file = File::parse(&data);
        assert_eq!(check(table(), file.base, &file), Ok(()));
    }

    /// A PE file's sections by offset in the image (as far as this test needs).
    struct File<'a> {
        data: &'a [u8],
        base: usize,
        /// Offset, size in the image, size in the file, file offset.
        sections: Vec<(usize, usize, usize, usize)>,
    }

    impl<'a> File<'a> {
        fn parse(data: &'a [u8]) -> File<'a> {
            let u16_at = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]) as usize;
            let u32_at =
                |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let pe = u32_at(0x3C);
            let count = u16_at(pe + 6);
            let optional = u16_at(pe + 20);
            let base =
                u64::from_le_bytes(data[pe + 24 + 24..pe + 24 + 32].try_into().unwrap()) as usize;
            let mut at = pe + 24 + optional;
            let mut sections = Vec::new();
            for _ in 0..count {
                let (vsize, va, rsize, raw) = (
                    u32_at(at + 8),
                    u32_at(at + 12),
                    u32_at(at + 16),
                    u32_at(at + 20),
                );
                sections.push((va, vsize, rsize, raw));
                at += 40;
            }
            File {
                data,
                base,
                sections,
            }
        }
    }

    impl Image for File<'_> {
        fn read(&self, rva: usize, out: &mut [u8]) -> bool {
            let Some(&(va, size, in_file, raw)) = self
                .sections
                .iter()
                .find(|(va, size, _, _)| (*va..va + size).contains(&rva))
            else {
                return false;
            };
            if rva + out.len() > va + size {
                return false;
            }
            // Past its bytes in the file a section is zeros when mapped.
            for (i, b) in out.iter_mut().enumerate() {
                let at = rva + i - va;
                *b = if at < in_file { self.data[raw + at] } else { 0 };
            }
            true
        }
    }
}
