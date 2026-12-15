//! Automatic `setcellwidths()` (FR-1). Neovim decides every cell width, so a
//! character the editor font draws wide must be two cells in Neovim too.
//! vima measures the East Asian Ambiguous characters (plus `[cellwidths]
//! include`, minus `exclude`) with the editor font and its fallback chain,
//! caches the result per font and hands the wide ones to
//! `require('vima.cellwidths').apply()`, which merges them with the user's own
//! `setcellwidths()` entries. Only a Neovim that keeps `:terminal` buffers out
//! of `setcellwidths()` asks for them (`has('term_ignore_cellwidths')`).

mod ambiguous;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gui_platform::{FontMetrics, FontRole, FontSpec, glyph_cells};

use crate::cache_file;
use crate::config::CellWidthsConfig;

/// Sorted, disjoint, non-adjacent inclusive code point ranges.
pub type Ranges = Vec<(u32, u32)>;

/// Sort `ranges` and merge the ones that overlap or touch.
pub fn coalesce(mut ranges: Vec<(u32, u32)>) -> Ranges {
    ranges.retain(|&(first, last)| first <= last);
    ranges.sort_unstable();
    let mut out: Ranges = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match out.last_mut() {
            Some((_, end)) if first <= end.saturating_add(1) => *end = (*end).max(last),
            _ => out.push((first, last)),
        }
    }
    out
}

/// The code points of `ranges` that are not in `holes` (both coalesced).
pub fn subtract(ranges: &[(u32, u32)], holes: &[(u32, u32)]) -> Ranges {
    let mut out = Vec::new();
    let mut holes = holes.iter().peekable();
    for &(first, last) in ranges {
        // The first code point of this range not yet known to be covered.
        let mut from = Some(first);
        while let Some(start) = from {
            let Some(&&(hole_first, hole_last)) = holes.peek() else {
                break;
            };
            if hole_last < start {
                holes.next();
                continue;
            }
            if hole_first > last {
                break;
            }
            if hole_first > start {
                out.push((start, hole_first - 1));
            }
            from = hole_last.checked_add(1).filter(|&next| next <= last);
            // A hole reaching past this range may cover the next one too.
            if hole_last < last {
                holes.next();
            }
        }
        if let Some(start) = from {
            out.push((start, last));
        }
    }
    out
}

/// The characters measured: East Asian Ambiguous ones from U+0100 (see
/// [`ambiguous`]) and `include`, without `exclude`.
pub fn candidates(config: &CellWidthsConfig) -> Ranges {
    let ranges = |list: &[crate::config::CodeRange]| -> Vec<(u32, u32)> {
        list.iter().map(|r| (r.first, r.last)).collect()
    };
    let mut wanted = ambiguous::AMBIGUOUS.to_vec();
    wanted.extend(ranges(&config.include));
    subtract(&coalesce(wanted), &coalesce(ranges(&config.exclude)))
}

/// The candidates the editor font (with its fallback chain) draws more than
/// 1.5 cells wide.
pub fn measure(fonts: &mut dyn FontMetrics, candidates: &[(u32, u32)]) -> Ranges {
    let mut wide: Ranges = Vec::new();
    for &(first, last) in candidates {
        for cp in first..=last {
            let Some(ch) = char::from_u32(cp) else {
                continue;
            };
            if glyph_cells(fonts.advance_in_cells(FontRole::Editor, ch)) < 2 {
                continue;
            }
            match wide.last_mut() {
                Some((_, end)) if *end + 1 == cp => *end = cp,
                _ => wide.push((cp, cp)),
            }
        }
    }
    wide
}

/// Everything a measurement depends on. Advances are compared in cells, so
/// the DPI is not part of it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub family: String,
    pub fallbacks: Vec<String>,
    /// `f32::to_bits` of the font size in points.
    pub size_bits: u32,
    /// [`fnv1a`] of the candidate ranges.
    pub candidates: u64,
}

impl Key {
    pub fn new(font: &FontSpec, candidates: &[(u32, u32)]) -> Self {
        Self {
            family: font.family.clone(),
            fallbacks: font.fallbacks.clone(),
            size_bits: font.size_pt.to_bits(),
            candidates: fnv1a(candidates),
        }
    }
}

/// FNV-1a over the ranges: stable across builds, unlike `DefaultHasher`.
fn fnv1a(ranges: &[(u32, u32)]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in ranges
        .iter()
        .flat_map(|&(first, last)| first.to_le_bytes().into_iter().chain(last.to_le_bytes()))
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Measurements of past launches in `<cache_dir>/cellwidths-cache.txt`, one
/// per line, newest first: `1 size_bits candidates family fallbacks wide`,
/// tab-separated; fallbacks are separated by U+001F and `wide` is
/// `2460-2473,203B` (hex). Only a measurement that took place is stored.
pub struct Cache {
    path: Option<PathBuf>,
}

const CACHE_VERSION: &str = "1";
const MAX_ENTRIES: usize = 16;

impl Cache {
    /// `None` keeps nothing on disk.
    pub fn new(dir: Option<&Path>) -> Self {
        Self {
            path: dir.map(|dir| dir.join("cellwidths-cache.txt")),
        }
    }

    pub fn lookup(&self, key: &Key) -> Option<Ranges> {
        cache_file::read_lines(self.path.as_deref()?)
            .iter()
            .filter_map(|line| parse(line))
            .find_map(|(k, wide)| (k == *key).then_some(wide))
    }

    pub fn store(&self, key: &Key, wide: &[(u32, u32)]) {
        let Some(path) = &self.path else { return };
        let names = std::iter::once(&key.family).chain(&key.fallbacks);
        if key.family.is_empty() || names.clone().any(|n| n.contains(char::is_control)) {
            return;
        }
        let line = [
            CACHE_VERSION.to_owned(),
            key.size_bits.to_string(),
            format!("{:016x}", key.candidates),
            key.family.clone(),
            key.fallbacks.join("\u{1f}"),
            wide.iter()
                .map(|&(first, last)| match first == last {
                    true => format!("{first:X}"),
                    false => format!("{first:X}-{last:X}"),
                })
                .collect::<Vec<_>>()
                .join(","),
        ]
        .join("\t");
        let keep = |line: &str| parse(line).is_some_and(|(k, _)| k != *key);
        cache_file::store_line(path, &line, keep, MAX_ENTRIES);
    }
}

fn parse(line: &str) -> Option<(Key, Ranges)> {
    let mut fields = line.split('\t');
    if fields.next()? != CACHE_VERSION {
        return None;
    }
    let size_bits = fields.next()?.parse().ok()?;
    let candidates = u64::from_str_radix(fields.next()?, 16).ok()?;
    let family = fields.next()?.to_owned();
    let fallbacks = match fields.next()? {
        "" => Vec::new(),
        list => list.split('\u{1f}').map(str::to_owned).collect(),
    };
    let wide = match fields.next()? {
        "" => Vec::new(),
        list => list
            .split(',')
            .map(|range| {
                let (first, last) = range.split_once('-').unwrap_or((range, range));
                Some((
                    u32::from_str_radix(first, 16).ok()?,
                    u32::from_str_radix(last, 16).ok()?,
                ))
            })
            .collect::<Option<Vec<_>>>()?,
    };
    if fields.next().is_some() || family.is_empty() {
        return None;
    }
    let key = Key {
        family,
        fallbacks,
        size_bits,
        candidates,
    };
    Some((key, wide))
}

/// What the session does next for the automatic cell widths.
#[derive(Debug, PartialEq)]
pub enum Action {
    Nothing,
    /// Send `require('vima.cellwidths').apply(generation, seq, wide)`.
    Apply {
        seq: u64,
        wide: Arc<Ranges>,
    },
    /// Measure `font` off the session thread, then call
    /// [`AutoWidths::on_measured`] with `key`.
    Measure {
        key: Key,
        font: FontSpec,
    },
}

/// The automatic cell widths of one session, across its connections.
pub struct AutoWidths {
    enabled: bool,
    candidates: Arc<Ranges>,
    cache: Cache,
    known: HashMap<Key, Arc<Ranges>>,
    font: FontSpec,
    /// This connection's Neovim asked for widths.
    wanted: bool,
    sent: Option<Key>,
    measuring: Option<Key>,
    seq: u64,
    acked: u64,
    settled: bool,
}

impl AutoWidths {
    pub fn new(config: &CellWidthsConfig, font: FontSpec, cache_dir: Option<&Path>) -> Self {
        Self {
            enabled: config.auto,
            candidates: Arc::new(candidates(config)),
            cache: Cache::new(cache_dir),
            known: HashMap::new(),
            font,
            wanted: false,
            sent: None,
            measuring: None,
            seq: 0,
            acked: 0,
            settled: false,
        }
    }

    pub fn candidates(&self) -> Arc<Ranges> {
        self.candidates.clone()
    }

    /// The widths this connection should have at startup are in place (or
    /// none are wanted).
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// A new connection: nothing is applied there yet.
    pub fn on_connection(&mut self) {
        self.wanted = false;
        self.sent = None;
        self.settled = false;
    }

    /// The runtime-lua SDK reported whether this Neovim takes widths.
    pub fn on_support(&mut self, supported: bool) -> Action {
        if !self.enabled || !supported {
            self.settled = true;
            return Action::Nothing;
        }
        self.wanted = true;
        self.next()
    }

    /// The editor font changed (`guifont`).
    pub fn on_font(&mut self, font: FontSpec) -> Action {
        self.font = font;
        if self.wanted {
            self.next()
        } else {
            Action::Nothing
        }
    }

    pub fn on_measured(&mut self, key: Key, wide: Ranges) -> Action {
        if self.measuring.as_ref() == Some(&key) {
            self.measuring = None;
        }
        self.cache.store(&key, &wide);
        self.known.insert(key, Arc::new(wide));
        // After a reconnect, wait until the new Neovim asks.
        if !self.wanted {
            return Action::Nothing;
        }
        let action = self.next();
        self.update_settled();
        action
    }

    /// Measuring failed; keep what Neovim has until the font changes again.
    pub fn on_measure_failed(&mut self, key: &Key) {
        if self.measuring.as_ref() == Some(key) {
            self.measuring = None;
        }
        self.settled = true;
    }

    /// Neovim applied (or refused) the widths sent as `seq`. Returns true
    /// when this settles the connection.
    pub fn on_applied(&mut self, seq: u64) -> bool {
        let was = self.settled;
        self.acked = self.acked.max(seq);
        self.update_settled();
        !was && self.settled
    }

    fn update_settled(&mut self) {
        let current = Key::new(&self.font, &self.candidates);
        if self.acked == self.seq && self.sent.as_ref() == Some(&current) {
            self.settled = true;
        }
    }

    fn next(&mut self) -> Action {
        let key = Key::new(&self.font, &self.candidates);
        if self.sent.as_ref() == Some(&key) {
            return Action::Nothing;
        }
        if !self.known.contains_key(&key)
            && let Some(wide) = self.cache.lookup(&key)
        {
            self.known.insert(key.clone(), Arc::new(wide));
        }
        if let Some(wide) = self.known.get(&key) {
            let wide = wide.clone();
            self.sent = Some(key);
            self.seq += 1;
            return Action::Apply {
                seq: self.seq,
                wide,
            };
        }
        if self.measuring.is_some() {
            // The result arrives first; `on_measured` comes back here.
            return Action::Nothing;
        }
        self.measuring = Some(key.clone());
        Action::Measure {
            key,
            font: self.font.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CodeRange;
    use gui_platform::MockFontMetrics;

    fn font(family: &str) -> FontSpec {
        FontSpec {
            family: family.into(),
            size_pt: 12.0,
            fallbacks: vec!["BIZ UDGothic".into(), "Segoe UI Emoji".into()],
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vima-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn coalesce_sorts_and_merges_overlapping_and_adjacent_ranges() {
        assert_eq!(
            coalesce(vec![(10, 12), (1, 2), (3, 3), (11, 20), (30, 29), (22, 25)]),
            [(1, 3), (10, 20), (22, 25)]
        );
        assert_eq!(
            coalesce(vec![(5, u32::MAX), (u32::MAX, u32::MAX)]),
            [(5, u32::MAX)]
        );
        assert_eq!(coalesce(vec![]), []);
    }

    #[test]
    fn subtract_splits_ranges_around_holes() {
        let ranges = [(10, 20), (30, 40), (50, 50)];
        assert_eq!(
            subtract(&ranges, &[(5, 10), (15, 16), (20, 31), (40, 60)]),
            [(11, 14), (17, 19), (32, 39)]
        );
        assert_eq!(subtract(&ranges, &[]), ranges);
        assert_eq!(subtract(&ranges, &[(0, u32::MAX)]), []);
        assert_eq!(subtract(&[(0, u32::MAX)], &[(1, u32::MAX)]), [(0, 0)]);
    }

    #[test]
    fn candidates_are_ambiguous_without_latin1_private_use_or_marks() {
        let all = candidates(&CellWidthsConfig::default());
        assert_eq!(coalesce(all.clone()), all, "sorted and coalesced");
        let has = |cp: u32| all.iter().any(|&(a, b)| (a..=b).contains(&cp));
        for cp in [
            0x2460, 0x2473, 0x203B, 0x2160, 0x2103, 0x2252, 0x2502, 0x0101,
        ] {
            assert!(has(cp), "U+{cp:04X}");
        }
        // Latin-1, combining marks, variation selectors, private use (Nerd
        // Font icons), format and narrow/wide characters are not measured.
        for cp in [
            0x00A7, 0x00D7, 0x0300, 0xFE0F, 0xE000, 0xF8FF, 0xF0000, 0x10FFFD, 0x00AD, 0x0041,
            0x3042,
        ] {
            assert!(!has(cp), "U+{cp:04X}");
        }
        let config = CellWidthsConfig {
            auto: true,
            include: vec![
                CodeRange {
                    first: 0xE000,
                    last: 0xE00F,
                },
                CodeRange {
                    first: 0x2600,
                    last: 0x2600,
                },
            ],
            exclude: vec![CodeRange {
                first: 0x2460,
                last: 0x2461,
            }],
        };
        let custom = candidates(&config);
        let has = |cp: u32| custom.iter().any(|&(a, b)| (a..=b).contains(&cp));
        assert!(has(0xE000) && has(0xE00F) && has(0x2600) && has(0x2462));
        assert!(!has(0x2460) && !has(0x2461) && !has(0xE010));
    }

    #[test]
    fn measure_keeps_what_the_font_draws_wider_than_one_and_a_half_cells() {
        let candidates = [(0x2000, 0x2600)];
        // MockFontMetrics: ① 1.6 cells, ※ and │ 2 cells, others 1 cell.
        assert_eq!(
            measure(&mut MockFontMetrics, &candidates),
            [(0x203B, 0x203B), (0x2460, 0x2460), (0x2502, 0x2502)]
        );
        // Neighbouring wide code points become one range.
        struct Wide;
        impl FontMetrics for Wide {
            fn primary_cell_metrics(
                &mut self,
                role: FontRole,
                dpi: gui_platform::DpiScale,
            ) -> gui_platform::CellMetrics {
                MockFontMetrics.primary_cell_metrics(role, dpi)
            }
            fn advance_in_cells(&mut self, _: FontRole, ch: char) -> f32 {
                if ('①'..='⑳').contains(&ch) {
                    2.0
                } else {
                    1.5
                }
            }
            fn set_font_spec(&mut self, _: FontRole, _: FontSpec) {}
        }
        assert_eq!(
            measure(&mut Wide, &[(0x2450, 0x2470), (0x2472, 0x2480)]),
            [(0x2460, 0x2470), (0x2472, 0x2473)]
        );
    }

    #[test]
    fn cache_key_follows_font_and_candidates_but_not_dpi() {
        let c = [(0x2460, 0x2473)];
        let key = Key::new(&font("UDEV Gothic"), &c);
        assert_eq!(key, Key::new(&font("UDEV Gothic"), &c));
        // Stable across runs and builds.
        assert_eq!(key.candidates, fnv1a(&[(0x2460, 0x2473)]));
        assert_eq!(fnv1a(&[]), 0xcbf2_9ce4_8422_2325);
        assert_ne!(fnv1a(&[(1, 2)]), fnv1a(&[(2, 1)]));
        let mut other = font("UDEV Gothic");
        other.size_pt = 13.0;
        assert_ne!(key, Key::new(&other, &c));
        other = font("UDEV Gothic");
        other.fallbacks.reverse();
        assert_ne!(key, Key::new(&other, &c));
        assert_ne!(key, Key::new(&font("Cascadia Mono"), &c));
        assert_ne!(key, Key::new(&font("UDEV Gothic"), &[(0x2460, 0x2472)]));
    }

    #[test]
    fn cache_round_trips_replaces_and_drops_garbage() {
        let dir = temp_dir("cellwidths-cache");
        let cache = Cache::new(Some(&dir));
        let c = [(0x2460, 0x2473)];
        let a = Key::new(&font("UDEV Gothic"), &c);
        let b = Key::new(&font("Sarasa Term J"), &c);
        assert_eq!(cache.lookup(&a), None);
        cache.store(&a, &[(0x2460, 0x2473), (0x203B, 0x203B)]);
        cache.store(&b, &[]);
        assert_eq!(
            cache.lookup(&a),
            Some(vec![(0x2460, 0x2473), (0x203B, 0x203B)])
        );
        assert_eq!(cache.lookup(&b), Some(vec![]));
        cache.store(&a, &[(0x2460, 0x2460)]);
        assert_eq!(cache.lookup(&a), Some(vec![(0x2460, 0x2460)]));
        let path = dir.join("cellwidths-cache.txt");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.starts_with("1\t"), "{text}");
        // Names a line cannot hold are not stored.
        let mut bad = font("Bad\tName");
        cache.store(&Key::new(&bad, &c), &[]);
        bad = font("Fine");
        bad.fallbacks.push("Bad\nName".into());
        cache.store(&Key::new(&bad, &c), &[]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        for n in 0..MAX_ENTRIES + 3 {
            cache.store(&Key::new(&font(&format!("Font {n}")), &c), &[]);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), MAX_ENTRIES);
        std::fs::write(&path, "garbage\n2\t1\t2\tX\t\t\n1\t1\tzz\tX\t\t\n").unwrap();
        assert_eq!(cache.lookup(&a), None);
        assert_eq!(Cache::new(None).lookup(&a), None);
        Cache::new(None).store(&a, &[]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn widths_are_applied_once_per_font_and_connection() {
        let dir = temp_dir("cellwidths-auto");
        let config = CellWidthsConfig::default();
        let mut auto = AutoWidths::new(&config, font("A"), Some(&dir));
        let key_a = Key::new(&font("A"), &auto.candidates());
        // Nothing happens before Neovim asks, even if the font changes.
        assert_eq!(auto.on_font(font("A")), Action::Nothing);
        assert!(!auto.settled());
        assert_eq!(
            auto.on_support(true),
            Action::Measure {
                key: key_a.clone(),
                font: font("A")
            }
        );
        // The font changes while measuring: wait for the running measurement.
        assert_eq!(auto.on_font(font("B")), Action::Nothing);
        let key_b = Key::new(&font("B"), &auto.candidates());
        assert_eq!(
            auto.on_measured(key_a.clone(), vec![(1, 2)]),
            Action::Measure {
                key: key_b.clone(),
                font: font("B")
            }
        );
        let Action::Apply { seq, wide } = auto.on_measured(key_b, vec![(3, 4)]) else {
            panic!("expected an apply")
        };
        assert_eq!((seq, &*wide), (1, &vec![(3, 4)]));
        assert!(!auto.settled());
        assert!(auto.on_applied(1));
        assert!(auto.settled());
        assert!(!auto.on_applied(1), "settles once");
        // Back to font A: known, no measuring.
        let Action::Apply { seq: 2, wide } = auto.on_font(font("A")) else {
            panic!("expected an apply")
        };
        assert_eq!(*wide, vec![(1, 2)]);
        assert_eq!(auto.on_font(font("A")), Action::Nothing, "already sent");

        // A restarted Neovim gets the widths again; a new session reads them
        // from the disk cache without measuring.
        auto.on_connection();
        assert!(!auto.settled());
        assert!(matches!(
            auto.on_support(true),
            Action::Apply { seq: 3, .. }
        ));
        let mut warm = AutoWidths::new(&config, font("A"), Some(&dir));
        let Action::Apply { wide, .. } = warm.on_support(true) else {
            panic!("expected the cached widths")
        };
        assert_eq!(*wide, vec![(1, 2)]);

        // A measurement finishing after a reconnect waits for the new Neovim
        // to ask: its SDK may not be attached yet.
        let mut restarting = AutoWidths::new(&config, font("D"), None);
        let Action::Measure { key, .. } = restarting.on_support(true) else {
            panic!("expected a measurement")
        };
        restarting.on_connection();
        assert_eq!(restarting.on_measured(key, vec![(5, 6)]), Action::Nothing);
        let Action::Apply { wide, .. } = restarting.on_support(true) else {
            panic!("expected the measured widths")
        };
        assert_eq!(*wide, vec![(5, 6)]);

        // Unsupported or disabled: settled at once, nothing measured.
        let mut stock = AutoWidths::new(&config, font("A"), None);
        assert_eq!(stock.on_support(false), Action::Nothing);
        assert!(stock.settled());
        assert_eq!(stock.on_font(font("B")), Action::Nothing);
        let off = CellWidthsConfig {
            auto: false,
            ..config
        };
        let mut disabled = AutoWidths::new(&off, font("A"), None);
        assert_eq!(disabled.on_support(true), Action::Nothing);
        assert!(disabled.settled());
        assert_eq!(disabled.on_font(font("B")), Action::Nothing);

        // A failed measurement settles and leaves Neovim alone.
        let mut failing = AutoWidths::new(&CellWidthsConfig::default(), font("C"), None);
        let Action::Measure { key, .. } = failing.on_support(true) else {
            panic!("expected a measurement")
        };
        failing.on_measure_failed(&key);
        assert!(failing.settled());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
