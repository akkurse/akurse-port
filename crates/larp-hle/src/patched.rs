//! The places in the title's code (RVAs of Series X 1.0.2.1) that `larp-hle`
//! writes over, verified against `larp-game`'s tables so no two hooks share a byte.

/// `len` bytes at `at` (an RVA) written over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patched {
    pub at: usize,
    pub len: usize,
    pub what: &'static str,
}

impl Patched {
    pub(crate) const fn new(at: usize, len: usize, what: &'static str) -> Self {
        Self { at, len, what }
    }
}

/// Every fixed place, whatever the switches say.
pub fn all() -> Vec<Patched> {
    let mut all = [
        crate::pengvin::patched(),
        crate::crashguard::patched(),
        crate::joinwake::patched(),
    ]
    .concat();
    #[cfg(windows)]
    {
        all.push(Patched::new(larp_loader::vehicle_notch::CALL_SITE, 5, "the call of the vehicle's trigger producer"));
        all.push(Patched::new(larp_loader::ps5_rumble::SLOT, 8, "the single-strength rumble's slot"));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_table(text: &str) -> Vec<(usize, usize, String)> {
        let mut found = Vec::new();
        for (i, _) in text.match_indices(" rva: ") {
            let rest = &text[i + 6..];
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap();
            let at = rest[..digits].parse().unwrap();
            let Some((name, bytes)) = rest[digits..].strip_prefix(", ").and_then(|r| r.split_once(": ")) else { continue };
            let Some(bytes) = bytes.strip_prefix('[').filter(|_| matches!(name, "entry" | "bytes" | "old" | "expect")) else {
                continue;
            };
            let len = bytes[..bytes.find(']').unwrap()].split(',').filter(|b| !b.trim().is_empty()).count();
            let before = &text[..i];
            let field = before[..before.rfind(['{', '[']).unwrap_or(0)].rsplit([',', '{', '[']).next().unwrap_or("").trim();
            found.push((at, len, format!("larp-game's table, {field}")));
        }
        found
    }

    fn games() -> Vec<(usize, usize, String)> {
        let build = &larp_game::KNOWN_BUILDS[0];
        assert!(crate::pengvin::known(build.blake3));
        let hooks = larp_game::hooks::hooks(build.blake3).unwrap();
        let mips = larp_game::mips::mips(build.blake3).unwrap();
        let mut all = in_table(&format!("{hooks:?}"));
        all.extend(in_table(&format!("{mips:?}")));
        all.extend(in_table(&format!("{:?}{:?}", build.denoiser_filters, build.denoiser_histories)));
        let mut push = |at: usize, len: usize, what: &str| all.push((at, len, what.to_owned()));
        let prompts = &build.key_prompts;
        push(prompts.class_lookup.0 as usize, prompts.class_lookup_entry.len(), "the prompts' class lookup");
        for &at in hooks.constant_alignments {
            push(at, 6, "a constant upload's alignment");
        }
        if let Some(v) = &hooks.aim_vignette {
            v.jumps().into_iter().for_each(|at| push(at, 2, "the aim vignette's jump"));
        }
        if let Some(c) = &hooks.capacities {
            c.wc_heap.into_iter().for_each(|(at, _)| push(at, 8, "the write-combined heap's size"));
            c.alias_pages.into_iter().for_each(|(at, ..)| push(at, 5, "the alias pool's page count"));
            c.alias_page_table_uses.into_iter().for_each(|(at, _)| push(at, 7, "a use of the alias pool's page table"));
            c.backbuffer_budget.into_iter().for_each(|(at, ..)| push(at, 5, "the back buffers' budget"));
        }
        all
    }

    fn overlaps(mut places: Vec<(usize, usize, String)>) -> Vec<String> {
        places.sort();
        let mut bad = Vec::new();
        for (i, a) in places.iter().enumerate() {
            for b in places[i + 1..].iter().take_while(|b| b.0 < a.0 + a.1) {
                bad.push(format!("+{:#x}..{:#x} ({}) and +{:#x}..{:#x} ({})", a.0, a.0 + a.1, a.2, b.0, b.0 + b.1, b.2));
            }
        }
        bad
    }

    #[test]
    fn should_patch_no_byte_of_the_title_twice() {
        let mut places: Vec<_> = all().into_iter().map(|p| (p.at, p.len, p.what.to_owned())).collect();
        assert!(places.iter().all(|p| p.0 != 0 && p.1 != 0));
        places.extend(games());
        let bad = overlaps(places);
        assert!(bad.is_empty(), "patched twice:\n{}", bad.join("\n"));
    }

    #[test]
    fn should_see_an_overlap_and_no_neighbour() {
        let at = |at, len| (at, len, String::new());
        assert!(overlaps(vec![at(0x10, 5), at(0x15, 5)]).is_empty());
        assert_eq!(overlaps(vec![at(0x14, 1), at(0x10, 5)]).len(), 1);
        assert_eq!(overlaps(vec![at(0x10, 5), at(0x10, 5), at(0x14, 9)]).len(), 3);
    }
}
