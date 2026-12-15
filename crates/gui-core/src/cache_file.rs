//! Best-effort, line-per-entry cache files shared by every launch. Readers
//! never see half a file: a writer replaces it in one rename. Every error is
//! ignored; a miss only costs the work the entry would have saved.

use std::path::Path;

/// The file's lines, or nothing when it cannot be read.
pub fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Put `line` first and keep at most `max_entries - 1` older lines for which
/// `keep` holds (drop the entry `line` replaces and anything unparsable).
pub fn store_line(path: &Path, line: &str, keep: impl Fn(&str) -> bool, max_entries: usize) {
    let lines: Vec<String> = std::iter::once(line.to_owned())
        .chain(read_lines(path).into_iter().filter(|old| keep(old)))
        .take(max_entries)
        .collect();
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, lines.join("\n") + "\n")?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    };
    if let Err(e) = write() {
        log::debug!("cache {}: {e}", path.display());
    }
}
