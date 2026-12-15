//! The grid's search box: free text across every column, `key:value` terms and `is:` filters.

use eframe::egui::{self, Color32};
use rustypackx_core::GameData;

/// Which column a `key:value` search term looks in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    TitleId,
    TitleName,
    Region,
    Version,
    Letter,
    XbeTitle,
    FolderName,
    IsoName,
    IsoChecksum,
    Section,
    Info,
}

impl Field {
    const ALL: [Self; 11] = [
        Self::TitleId,
        Self::TitleName,
        Self::Region,
        Self::Version,
        Self::Letter,
        Self::XbeTitle,
        Self::FolderName,
        Self::IsoName,
        Self::IsoChecksum,
        Self::Section,
        Self::Info,
    ];

    fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "id" | "titleid" | "tid" => Self::TitleId,
            "title" | "name" => Self::TitleName,
            "region" | "reg" => Self::Region,
            "version" | "ver" => Self::Version,
            "letter" => Self::Letter,
            "xbe" => Self::XbeTitle,
            "folder" => Self::FolderName,
            "iso" => Self::IsoName,
            "crc" | "checksum" => Self::IsoChecksum,
            "list" | "section" => Self::Section,
            "info" => Self::Info,
            _ => return None,
        })
    }

    fn get(self, g: &GameData) -> &str {
        match self {
            Self::TitleId => &g.title_id,
            Self::TitleName => &g.title_name,
            Self::Region => &g.region,
            Self::Version => &g.version,
            Self::Letter => &g.letter,
            Self::XbeTitle => &g.xbe_title,
            Self::FolderName => &g.folder_name,
            Self::IsoName => &g.iso_name,
            Self::IsoChecksum => &g.iso_checksum,
            Self::Section => &g.section,
            Self::Info => &g.info,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Ticked,
    Unticked,
    Invalid,
    Selected,
    Found,
    Done,
    Clash,
}

/// Per-row facts the `is:` filters look at.
#[derive(Clone, Copy, Default)]
pub struct RowState {
    pub selected: bool,
    /// Seen in the input folder by the last check.
    pub found: bool,
    /// Its output folder exists.
    pub done: bool,
    /// Gets in another entry's way (same XBE identity, or same output folder while ticked).
    pub clash: bool,
}

/// A parsed search: every term must match. `key:value` limits a term to one column,
/// `is:ticked`, `is:unticked`, `is:invalid`, `is:selected`, `is:found`, `is:done`, `is:clash` filter by state.
#[derive(Default)]
pub struct Query {
    terms: Vec<(Option<Field>, String)>,
    flags: Vec<Flag>,
}

impl Query {
    pub fn parse(text: &str) -> Self {
        let mut query = Self::default();
        for token in text.split_whitespace() {
            let lower = token.to_lowercase();
            if let Some((key, value)) = lower.split_once(':') {
                if key == "is" {
                    match value {
                        "ticked" | "process" => query.flags.push(Flag::Ticked),
                        "unticked" => query.flags.push(Flag::Unticked),
                        "invalid" => query.flags.push(Flag::Invalid),
                        "selected" => query.flags.push(Flag::Selected),
                        "found" => query.flags.push(Flag::Found),
                        "done" => query.flags.push(Flag::Done),
                        "clash" | "duplicate" => query.flags.push(Flag::Clash),
                        _ => {}
                    }
                    continue;
                }
                if let Some(field) = Field::from_key(key) {
                    if !value.is_empty() {
                        query.terms.push((Some(field), value.to_string()));
                    }
                    continue;
                }
            }
            query.terms.push((None, lower));
        }
        query
    }

    pub fn matches(&self, g: &GameData, state: RowState) -> bool {
        let flags = self.flags.iter().all(|f| match f {
            Flag::Ticked => g.is_process(),
            Flag::Unticked => !g.is_process(),
            Flag::Invalid => !g.is_valid(),
            Flag::Selected => state.selected,
            Flag::Found => state.found,
            Flag::Done => state.done,
            Flag::Clash => state.clash,
        });
        flags
            && self.terms.iter().all(|(field, term)| match field {
                Some(f) => f.get(g).to_lowercase().contains(term.as_str()),
                None => Field::ALL.iter().any(|f| f.get(g).to_lowercase().contains(term.as_str())),
            })
    }

    /// Lower-case words to highlight in the grid.
    pub fn highlights(&self) -> Vec<String> {
        self.terms.iter().map(|(_, t)| t.clone()).collect()
    }
}

/// Lays out `text` with every occurrence of `terms` highlighted.
pub fn highlight_job(
    text: &str,
    terms: &[String],
    font: egui::FontId,
    color: Color32,
    mark: Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let plain = egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
    let lower = text.to_lowercase();
    // Byte offsets only line up when lower-casing keeps the length.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    if lower.len() == text.len() {
        for term in terms.iter().filter(|t| !t.is_empty()) {
            let mut from = 0;
            while let Some(at) = lower[from..].find(term.as_str()) {
                let start = from + at;
                ranges.push((start, start + term.len()));
                from = start + term.len();
            }
        }
    }
    ranges.sort();
    let mut at = 0;
    for (start, end) in ranges {
        let start = start.max(at);
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        job.append(&text[at..start], 0.0, plain.clone());
        job.append(&text[start..end], 0.0, egui::TextFormat { background: mark, ..plain.clone() });
        at = end;
    }
    job.append(&text[at..], 0.0, plain);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(title: &str, region: &str, id: &str) -> GameData {
        GameData { title_name: title.into(), region: region.into(), title_id: id.into(), ..Default::default() }
    }

    #[test]
    fn query_matches_any_column_and_keyed_terms() {
        let halo = game("Halo 2", "USA", "4D530064");
        let q = Query::parse("halo region:usa");
        assert!(q.matches(&halo, RowState::default()));
        assert!(!Query::parse("halo region:pal").matches(&halo, RowState::default()));
        assert!(Query::parse("4d53").matches(&halo, RowState::default()));
        assert!(!Query::parse("is:selected").matches(&halo, RowState::default()));
        assert!(Query::parse("is:selected").matches(&halo, RowState { selected: true, ..Default::default() }));
        // Unknown keys are plain text.
        assert!(!Query::parse("foo:bar").matches(&halo, RowState::default()));
    }

    #[test]
    fn highlight_splits_matches() {
        let job = highlight_job("Halo 2 Halo", &["halo".into()], egui::FontId::default(), Color32::WHITE, Color32::RED);
        let marked = job.sections.iter().filter(|s| s.format.background == Color32::RED).count();
        assert_eq!(marked, 2);
        assert_eq!(job.text, "Halo 2 Halo");
    }
}
