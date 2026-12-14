use std::path::{Path, PathBuf};

/// Returns the slice files that make up a (possibly split) image.
///
/// `Game.1.iso` expands to every `Game.?.iso` next to it, sorted; any other name is
/// returned on its own. Matching is case-insensitive like the Windows file APIs.
pub fn slices_from_file(file: &Path) -> Vec<PathBuf> {
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if let Some((stem, ext)) = split_slice_name(name) {
        let dir = match file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                matches_slice_pattern(&n, stem, ext)
            })
            .map(|e| match file.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.join(e.file_name()),
                _ => PathBuf::from(e.file_name()),
            })
            .collect();
        found.sort();
        if !found.is_empty() {
            return found;
        }
    }
    vec![file.to_path_buf()]
}

/// Splits `Name.1.iso` into (`Name`, `.iso`) when the sub-extension is a single digit.
fn split_slice_name(name: &str) -> Option<(&str, &str)> {
    let dot = name.rfind('.')?;
    let (without_ext, ext) = (&name[..dot], &name[dot..]);
    let sub_dot = without_ext.rfind('.')?;
    let sub = &without_ext[sub_dot + 1..];
    if sub.len() == 1 && sub.chars().all(|c| c.is_ascii_digit()) { Some((&without_ext[..sub_dot], ext)) } else { None }
}

fn matches_slice_pattern(name: &str, stem: &str, ext: &str) -> bool {
    // Pattern `{stem}.?{ext}`
    let lower = name.to_lowercase();
    let stem = format!("{}.", stem.to_lowercase());
    let ext = ext.to_lowercase();
    lower.len() == stem.len() + 1 + ext.len()
        && lower.starts_with(&stem)
        && lower.ends_with(&ext)
        && lower.is_char_boundary(stem.len() + 1)
}

/// Strips a `.1` / `.2` slice suffix: `Game.1.iso` -> `Game`.
pub fn name_from_slice(file: &Path) -> String {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    match stem.rsplit_once('.') {
        Some((base, "1")) | Some((base, "2")) => base.to_string(),
        _ => stem.to_string(),
    }
}

/// `Game.iso` + index 2 -> `Game.2.iso` in the same folder.
pub(crate) fn slice_path(output: &Path, index: usize) -> PathBuf {
    let stem = output.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let ext = output.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    output.with_file_name(format!("{stem}.{index}{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_names() {
        assert_eq!(split_slice_name("Game.1.iso"), Some(("Game", ".iso")));
        assert_eq!(split_slice_name("Repackinator.2.temp"), Some(("Repackinator", ".temp")));
        assert_eq!(split_slice_name("Game.iso"), None);
        assert_eq!(split_slice_name("Game.12.iso"), None);
        assert!(matches_slice_pattern("game.2.ISO", "Game", ".iso"));
        assert!(!matches_slice_pattern("Game.iso", "Game", ".iso"));
        assert_eq!(name_from_slice(Path::new("x/Halo.1.iso")), "Halo");
        assert_eq!(name_from_slice(Path::new("x/Halo.iso")), "Halo");
        assert_eq!(slice_path(Path::new("a/Halo.iso"), 2), Path::new("a/Halo.2.iso"));
    }
}
