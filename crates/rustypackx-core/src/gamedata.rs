//! The RepackList game database.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{json, resources, utility};

/// One title in RepackList.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GameData {
    #[serde(rename = "List", default)]
    pub section: String,
    #[serde(rename = "Title ID", default)]
    pub title_id: String,
    #[serde(rename = "Title Name", default)]
    pub title_name: String,
    #[serde(rename = "Version", default)]
    pub version: String,
    #[serde(rename = "Region", default)]
    pub region: String,
    #[serde(rename = "Letter", default)]
    pub letter: String,
    #[serde(rename = "XBE Title", default)]
    pub xbe_title: String,
    #[serde(rename = "Folder Name", default)]
    pub folder_name: String,
    #[serde(rename = "ISO Name", default)]
    pub iso_name: String,
    #[serde(rename = "ISO Checksum", default)]
    pub iso_checksum: String,
    #[serde(rename = "Process", default)]
    pub process: String,
    #[serde(rename = "Category", default)]
    pub category: String,
    #[serde(rename = "Info", default)]
    pub info: String,
    /// Any other keys (e.g. the legacy "Link"), kept so saving does not lose them.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// FATX name limits used for the "Show Invalid" filter.
pub const MAX_XBE_TITLE: usize = 40;
pub const MAX_FOLDER_NAME: usize = 42;
pub const MAX_ISO_NAME: usize = 36;

impl GameData {
    pub fn is_process(&self) -> bool {
        self.process.eq_ignore_ascii_case("Y")
    }

    pub fn set_process(&mut self, process: bool) {
        self.process = if process { "Y" } else { "N" }.to_string();
    }

    pub fn is_valid_xbe_title(&self) -> bool {
        self.xbe_title.chars().count() <= MAX_XBE_TITLE && utility::validate_fatx(&self.xbe_title)
    }

    pub fn is_valid_folder_name(&self) -> bool {
        self.folder_name.chars().count() <= MAX_FOLDER_NAME && utility::validate_fatx(&self.folder_name)
    }

    pub fn is_valid_iso_name(&self) -> bool {
        self.iso_name.chars().count() <= MAX_ISO_NAME && utility::validate_fatx(&self.iso_name)
    }

    pub fn is_valid(&self) -> bool {
        self.is_valid_xbe_title() && self.is_valid_folder_name() && self.is_valid_iso_name()
    }

    /// Matches on the identity read from a game's XBE certificate.
    pub fn matches(&self, title_id: &str, region: &str, version: &str) -> bool {
        self.title_id == title_id && self.region == region && self.version == version
    }

    pub fn in_section(&self, section: Option<&str>) -> bool {
        section.is_none_or(|s| crate::is_all_sections(s) || self.section.eq_ignore_ascii_case(s))
    }
}

pub fn default_path() -> Option<PathBuf> {
    utility::application_path().map(|p| p.join("RepackList.json"))
}

pub fn load_from(path: &Path) -> std::io::Result<Vec<GameData>> {
    let text = std::fs::read_to_string(path)?;
    json::from_str(&text).map_err(std::io::Error::other)
}

/// Loads RepackList.json from the application folder, creating it from the built-in copy.
pub fn load() -> std::io::Result<Vec<GameData>> {
    let path = default_path().ok_or_else(|| std::io::Error::other("Unable to find the application folder."))?;
    if !path.exists() {
        std::fs::write(&path, resources::REPACK_LIST)?;
    }
    load_from(&path)
}

pub fn save_to(path: &Path, games: &[GameData]) -> std::io::Result<()> {
    let text = json::to_dotnet_string(&games).map_err(std::io::Error::other)?;
    // Write via a temporary file so an interrupted save cannot truncate the database.
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

pub fn save(games: &[GameData]) -> std::io::Result<()> {
    let path = default_path().ok_or_else(|| std::io::Error::other("Unable to find the application folder."))?;
    save_to(&path, games)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_list_round_trips() {
        let text = std::str::from_utf8(resources::REPACK_LIST).unwrap();
        let games: Vec<GameData> = json::from_str(text).unwrap();
        assert!(games.len() > 2000);
        let saved = json::to_dotnet_string(&games).unwrap();
        let normalise = |s: &str| s.trim_start_matches('\u{feff}').replace("\r\n", "\n").trim_end().to_string();
        assert_eq!(normalise(&saved), normalise(text));
    }
}

/// Cuts `value` to the FATX character set and `max` characters (for suggested names).
pub fn to_fatx(value: &str, max: usize) -> String {
    let mut out = String::new();
    for c in value.chars() {
        let c = match c {
            ':' | '/' | '\\' | '|' => '-',
            c if c.is_whitespace() => ' ',
            c if utility::validate_fatx(c.encode_utf8(&mut [0; 4])) => c,
            _ => continue,
        };
        if c == ' ' && (out.is_empty() || out.ends_with(' ')) {
            continue;
        }
        out.push(c);
    }
    let out: String = out.trim().chars().take(max).collect();
    out.trim_end().to_string()
}

/// A new list entry for a game identified from its XBE, with names suggested from its title.
pub fn suggest_entry(section: &str, title_id: &str, region: &str, version: &str, title: &str) -> GameData {
    let title = title.trim();
    let letter = match title.chars().find(|c| c.is_ascii_alphanumeric()) {
        Some(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase().to_string(),
        _ => "#".into(),
    };
    GameData {
        section: section.to_string(),
        title_id: title_id.to_string(),
        title_name: title.to_string(),
        version: version.to_string(),
        region: region.to_string(),
        letter,
        xbe_title: to_fatx(title, MAX_XBE_TITLE),
        folder_name: to_fatx(title, MAX_FOLDER_NAME),
        iso_name: to_fatx(title, MAX_ISO_NAME),
        process: "Y".into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod suggest_tests {
    use super::*;

    #[test]
    fn suggested_names_are_valid() {
        let g = suggest_entry(
            "Main",
            "4D530064",
            "USA",
            "00000001",
            "Halo 2: Multiplayer Map Pack — Special Edition Deluxe",
        );
        assert!(g.is_valid(), "{g:?}");
        assert_eq!(g.letter, "H");
        assert!(g.folder_name.starts_with("Halo 2- Multiplayer"), "{}", g.folder_name);
        assert!(g.iso_name.chars().count() <= MAX_ISO_NAME);
        assert_eq!(suggest_entry("Main", "", "", "", "007: Nightfire").letter, "#");
    }
}
