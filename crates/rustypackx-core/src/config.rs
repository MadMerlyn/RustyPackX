//! config.json, compatible with Repackinator's (enums are stored as numbers).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_repr::{Deserialize_repr, Serialize_repr};

use crate::{json, utility};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum GameDataFilter {
    Scrub = 0,
    Process,
    TitleId,
    Region,
    Version,
    #[default]
    TitleName,
    Letter,
    XbeTitle,
    FolderName,
    IsoName,
    IsoChecksum,
}

impl GameDataFilter {
    pub const ALL: [Self; 11] = [
        Self::Scrub,
        Self::Process,
        Self::TitleId,
        Self::Region,
        Self::Version,
        Self::TitleName,
        Self::Letter,
        Self::XbeTitle,
        Self::FolderName,
        Self::IsoName,
        Self::IsoChecksum,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Scrub => "Scrub",
            Self::Process => "Process",
            Self::TitleId => "Title ID",
            Self::Region => "Region",
            Self::Version => "Version",
            Self::TitleName => "Title Name",
            Self::Letter => "Letter",
            Self::XbeTitle => "XBE Title",
            Self::FolderName => "Folder Name",
            Self::IsoName => "ISO Name",
            Self::IsoChecksum => "ISO Checksum",
        }
    }

    /// The field this filter searches, or `None` for filters that match everything.
    pub fn field(self, game: &crate::GameData) -> Option<&str> {
        Some(match self {
            Self::Scrub => return None,
            Self::Process => &game.process,
            Self::TitleId => &game.title_id,
            Self::Region => &game.region,
            Self::Version => &game.version,
            Self::TitleName => &game.title_name,
            Self::Letter => &game.letter,
            Self::XbeTitle => &game.xbe_title,
            Self::FolderName => &game.folder_name,
            Self::IsoName => &game.iso_name,
            Self::IsoChecksum => &game.iso_checksum,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum GroupingOption {
    #[default]
    None = 0,
    Region,
    Letter,
    RegionLetter,
    LetterRegion,
}

impl GroupingOption {
    pub const ALL: [Self; 5] = [Self::None, Self::Region, Self::Letter, Self::RegionLetter, Self::LetterRegion];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Region => "Region",
            Self::Letter => "Letter",
            Self::RegionLetter => "Region Letter",
            Self::LetterRegion => "Letter Region",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum CompressOption {
    #[default]
    None = 0,
    Cci,
}

impl CompressOption {
    pub const ALL: [Self; 2] = [Self::None, Self::Cci];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Cci => "CCI",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum ScrubOption {
    None = 0,
    #[default]
    Scrub,
    TrimScrub,
}

impl ScrubOption {
    pub const ALL: [Self; 3] = [Self::None, Self::Scrub, Self::TrimScrub];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Scrub => "Scrub",
            Self::TrimScrub => "TrimScrub",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Config {
    pub section: String,
    pub filter_type: GameDataFilter,
    pub compare_first: String,
    pub compare_second: String,
    pub grouping_option: GroupingOption,
    pub uppercase: bool,
    pub compress_option: CompressOption,
    pub scrub_option: ScrubOption,
    pub recurse_input: bool,
    pub no_split: bool,
    pub input_path: String,
    pub output_path: String,
    pub unpack_path: String,
    pub trainer_path: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            section: "Main".into(),
            filter_type: GameDataFilter::TitleName,
            compare_first: String::new(),
            compare_second: String::new(),
            grouping_option: GroupingOption::None,
            uppercase: false,
            compress_option: CompressOption::None,
            scrub_option: ScrubOption::Scrub,
            recurse_input: false,
            no_split: false,
            input_path: String::new(),
            output_path: String::new(),
            unpack_path: String::new(),
            trainer_path: String::new(),
        }
    }
}

impl Config {
    pub fn default_path() -> Option<PathBuf> {
        utility::application_path().map(|p| p.join("config.json"))
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|t| json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Loads config.json from the application folder, or defaults.
    pub fn load() -> Self {
        Self::default_path().map(|p| Self::load_from(&p)).unwrap_or_default()
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let text = json::to_dotnet_string(self).map_err(std::io::Error::other)?;
        std::fs::write(path, text)
    }

    pub fn save(&self) -> std::io::Result<()> {
        match Self::default_path() {
            Some(path) => self.save_to(&path),
            None => Ok(()),
        }
    }
}
