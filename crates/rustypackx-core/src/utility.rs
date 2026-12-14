use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Folder containing the running executable (where config.json and RepackList.json live).
pub fn application_path() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

const FATX_CHARS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz 0123456789!#$%&'()-.@[]^_`{}~";

/// True if every character is allowed in a FATX file name.
pub fn validate_fatx(value: &str) -> bool {
    value.chars().all(|c| FATX_CHARS.contains(c))
}

/// Title IDs a trainer (`.etm`) applies to.
pub fn etm_title_ids(etm: &[u8]) -> HashSet<u32> {
    let mut result = HashSet::new();
    let read = |o: usize| etm.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    if read(0) != Some(etm.len() as u32) {
        return result;
    }
    const ETM_ID_LIST: usize = 0x12;
    let Some(mut offset) = read(ETM_ID_LIST).map(|o| o as usize) else { return result };
    for _ in 0..3 {
        match read(offset) {
            Some(0) | None => break,
            Some(id) => {
                result.insert(id);
            }
        }
        offset += 4;
    }
    result
}

/// Finds a trainer in `trainer_path` that targets `title_id`.
pub fn find_matching_etm(trainer_path: &str, title_id: u32) -> Option<Vec<u8>> {
    if trainer_path.is_empty() {
        return None;
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(trainer_path)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("etm")))
        .collect();
    files.sort();
    files.into_iter().filter_map(|f| std::fs::read(f).ok()).find(|etm| etm_title_ids(etm).contains(&title_id))
}

/// .NET `Path.GetExtension` of a file name, lower-cased (".iso"), or empty.
pub fn extension_lower(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_lowercase())).unwrap_or_default()
}

pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etm_ids() {
        let mut etm = vec![0u8; 0x30];
        let len = etm.len() as u32;
        etm[0..4].copy_from_slice(&len.to_le_bytes());
        etm[0x12..0x16].copy_from_slice(&0x20u32.to_le_bytes());
        etm[0x20..0x24].copy_from_slice(&0x4D530004u32.to_le_bytes());
        etm[0x24..0x28].copy_from_slice(&0x4D530005u32.to_le_bytes());
        let ids = etm_title_ids(&etm);
        assert_eq!(ids, HashSet::from([0x4D530004, 0x4D530005]));
        assert!(validate_fatx("Halo - Combat Evolved (USA)"));
        assert!(!validate_fatx("Halo: CE"));
    }
}
