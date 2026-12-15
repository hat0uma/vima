//! Best-effort cache of the main grid size a window gets, so normal mode can
//! send `nvim_ui_attach` the moment Neovim is spawned (NFR-4), before the
//! window and the DirectWrite metrics exist.
//!
//! `%LOCALAPPDATA%\vima\grid-cache.txt` holds one entry per line:
//! `width height dpi size_pt_bits cols rows family`, tab-separated, newest
//! first. Every error is ignored: a miss only costs one resize.
use std::path::{Path, PathBuf};

/// Entries kept; older ones are dropped.
const MAX_ENTRIES: usize = 16;

/// What decides the grid of a new main window: its configured client size,
/// the system DPI and the editor font.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub family: String,
    /// `f32::to_bits` of the font size in points.
    pub size_bits: u32,
}

fn path() -> Option<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(dir).join("vima").join("grid-cache.txt"))
}

fn parse(line: &str) -> Option<(Key, (u32, u32))> {
    let mut fields = line.splitn(7, '\t');
    let mut num = || fields.next()?.parse::<u32>().ok();
    let (width, height, dpi, size_bits, cols, rows) =
        (num()?, num()?, num()?, num()?, num()?, num()?);
    let family = fields.next()?.to_owned();
    (cols > 0 && rows > 0).then_some((
        Key {
            width,
            height,
            dpi,
            family,
            size_bits,
        },
        (cols, rows),
    ))
}

fn format(key: &Key, (cols, rows): (u32, u32)) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{cols}\t{rows}\t{}",
        key.width, key.height, key.dpi, key.size_bits, key.family
    )
}

pub fn lookup(key: &Key) -> Option<(u32, u32)> {
    lookup_in(&path()?, key)
}

pub fn store(key: &Key, grid: (u32, u32)) {
    if let Some(path) = path() {
        store_in(&path, key, grid);
    }
}

fn lookup_in(path: &Path, key: &Key) -> Option<(u32, u32)> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .filter_map(parse)
        .find_map(|(k, grid)| (k == *key).then_some(grid))
}

fn store_in(path: &Path, key: &Key, grid: (u32, u32)) {
    if key.family.contains(['\t', '\r', '\n']) || grid.0 == 0 || grid.1 == 0 {
        return;
    }
    let old = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<String> = std::iter::once(format(key, grid))
        .chain(
            old.lines()
                .filter(|line| parse(line).is_some_and(|(k, _)| k != *key))
                .map(str::to_owned),
        )
        .take(MAX_ENTRIES)
        .collect();
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Replace the file in one step so a concurrent launch never reads
        // half of it.
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, lines.join("\n") + "\n")?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    if let Err(e) = write() {
        log::debug!("grid cache {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(width: u32, family: &str) -> Key {
        Key {
            width,
            height: 800,
            dpi: 144,
            family: family.into(),
            size_bits: 11.5f32.to_bits(),
        }
    }

    #[test]
    fn stores_looks_up_and_replaces_entries() {
        let dir = std::env::temp_dir().join(format!("vima-grid-cache-{}", std::process::id()));
        let path = dir.join("grid-cache.txt");
        let _ = std::fs::remove_dir_all(&dir);
        let a = key(1280, "Cascadia Mono");
        let b = key(1280, "UDEV Gothic 35NF");
        assert_eq!(lookup_in(&path, &a), None);
        store_in(&path, &a, (142, 38));
        store_in(&path, &b, (150, 40));
        assert_eq!(lookup_in(&path, &a), Some((142, 38)));
        assert_eq!(lookup_in(&path, &b), Some((150, 40)));
        assert_eq!(lookup_in(&path, &key(1024, "Cascadia Mono")), None);
        // A new measurement replaces the old one instead of adding a line.
        store_in(&path, &a, (140, 37));
        assert_eq!(lookup_in(&path, &a), Some((140, 37)));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.starts_with("1280\t800\t144\t"), "newest first: {text}");
        // Invalid input is ignored; the cache keeps at most MAX_ENTRIES.
        store_in(&path, &key(1, "bad\tname"), (1, 1));
        store_in(&path, &key(2, "Cascadia Mono"), (0, 5));
        for width in 0..MAX_ENTRIES as u32 + 4 {
            store_in(&path, &key(2000 + width, "Cascadia Mono"), (10, 10));
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), MAX_ENTRIES);
        assert!(!text.contains("bad"));
        std::fs::write(&path, "garbage\n1\t2\n").unwrap();
        assert_eq!(lookup_in(&path, &a), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn family_with_spaces_round_trips() {
        let k = key(1280, "Sarasa Term J Nerd Font");
        assert_eq!(parse(&format(&k, (99, 30))), Some((k, (99, 30))));
        assert_eq!(parse("1\t2\t3\t4\t0\t6\tX"), None);
    }
}
