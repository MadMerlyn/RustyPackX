//! List entries that get in each other's way.

use std::collections::HashMap;

use crate::repacker::output_names;
use crate::{Config, GameData};

/// Why an entry is flagged, keyed by list index.
///
/// - Same Title ID, region and version in the same list: an image can only ever match the first
///   (archives are still told apart by their CRC).
/// - Two or more *ticked* entries writing to the same output folder: one would replace the other.
pub fn find_clashes(games: &[GameData], config: &Config) -> HashMap<usize, String> {
    let mut found: HashMap<usize, String> = HashMap::new();
    let describe = |i: usize| {
        let g = &games[i];
        let title = if g.title_name.is_empty() { &g.folder_name } else { &g.title_name };
        format!("{title} (v{})", g.version.trim_start_matches('0'))
    };

    let mut by_identity: HashMap<(String, &str, &str, &str), Vec<usize>> = HashMap::new();
    for (i, g) in games.iter().enumerate() {
        if g.title_id.is_empty() {
            continue;
        }
        by_identity
            .entry((g.section.to_lowercase(), g.title_id.as_str(), g.region.as_str(), g.version.as_str()))
            .or_default()
            .push(i);
    }
    for group in by_identity.values().filter(|g| g.len() > 1) {
        for &i in group {
            let others: Vec<String> = group.iter().filter(|&&j| j != i).map(|&j| describe(j)).collect();
            let rank = if group[0] == i {
                "Images with this XBE match this entry"
            } else {
                "Images with this XBE never match this entry (an earlier one wins)"
            };
            found.insert(
                i,
                format!(
                    "Same Title ID, region and version as: {}. {rank}; archives are told apart by CRC.",
                    others.join(", ")
                ),
            );
        }
    }

    let mut by_folder: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, g) in games.iter().enumerate().filter(|(_, g)| g.is_process()) {
        if let Ok(names) = output_names(g, config) {
            by_folder.entry(names.folder.to_string_lossy().to_lowercase()).or_default().push(i);
        }
    }
    for group in by_folder.values().filter(|g| g.len() > 1) {
        for &i in group {
            let others: Vec<String> = group.iter().filter(|&&j| j != i).map(|&j| describe(j)).collect();
            let text = format!(
                "Ticked, and writes to the same output folder as: {}. One would replace the other.",
                others.join(", ")
            );
            found.entry(i).and_modify(|t| *t = format!("{t}\n{text}")).or_insert(text);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str, version: &str, folder: &str, ticked: bool) -> GameData {
        GameData {
            section: "Main".into(),
            title_id: id.into(),
            region: "USA".into(),
            version: version.into(),
            title_name: folder.into(),
            letter: "A".into(),
            xbe_title: folder.into(),
            folder_name: folder.into(),
            iso_name: folder.into(),
            process: if ticked { "Y" } else { "N" }.into(),
            ..Default::default()
        }
    }

    #[test]
    fn flags_shared_identity_and_ticked_folder_clashes() {
        let config = Config { output_path: "out".into(), ..Default::default() };
        let games = vec![
            game("11111111", "00000001", "Alpha", false),
            game("11111111", "00000001", "Beta", false),
            game("22222222", "00000001", "Gamma", true),
            game("22222222", "00000002", "Gamma", true),
            game("33333333", "00000001", "Delta", true),
            game("33333333", "00000002", "Delta", false),
        ];
        let clashes = find_clashes(&games, &config);
        assert!(clashes[&0].contains("match this entry"));
        assert!(clashes[&1].contains("never match"));
        assert!(clashes[&2].contains("same output folder"));
        assert!(clashes.contains_key(&3));
        // Only one of the Delta versions is ticked: no clash.
        assert!(!clashes.contains_key(&4) && !clashes.contains_key(&5));
    }
}
