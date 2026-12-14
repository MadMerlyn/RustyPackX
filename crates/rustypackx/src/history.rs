//! Undo / redo for the game list.

use eframe::egui;
use rustypackx_core::GameData;

const MAX_STEPS: usize = 200;

/// One reversible change to one row.
#[derive(Clone)]
pub enum Change {
    /// Row `index` held this before.
    Row(usize, GameData),
    /// Row `index` was appended (undo removes it).
    Added(usize),
    /// Row `index` was removed (undo puts it back).
    Removed(usize, GameData),
}

#[derive(Default)]
pub struct History {
    undo: Vec<Vec<Change>>,
    redo: Vec<Vec<Change>>,
    /// The text field and row the last step came from, so typing in one cell is one step.
    last_edit: Option<(egui::Id, usize)>,
    /// Bumped on every change, so the app knows when to recheck for unsaved edits.
    pub revision: u64,
}

impl History {
    pub fn record(&mut self, changes: Vec<Change>) {
        self.revision += 1;
        self.last_edit = None;
        if changes.is_empty() {
            return;
        }
        self.undo.push(changes);
        if self.undo.len() > MAX_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// A cell edit: continuous typing in the same field (`focus`) of the same row is merged.
    pub fn record_edit(&mut self, focus: Option<egui::Id>, index: usize, before: GameData) {
        if let Some(id) = focus
            && self.last_edit == Some((id, index))
        {
            self.revision += 1;
            return;
        }
        self.record(vec![Change::Row(index, before)]);
        self.last_edit = focus.map(|id| (id, index));
    }

    /// Something other than a user edit changed the list (a run, a reload).
    pub fn touch(&mut self) {
        self.revision += 1;
        self.last_edit = None;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self, games: &mut Vec<GameData>) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        let inverse = apply(step, games);
        self.redo.push(inverse);
        self.touch();
        true
    }

    pub fn redo(&mut self, games: &mut Vec<GameData>) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        let inverse = apply(step, games);
        self.undo.push(inverse);
        self.touch();
        true
    }
}

/// Applies a step (last change first) and returns the step that reverses it.
fn apply(step: Vec<Change>, games: &mut Vec<GameData>) -> Vec<Change> {
    let mut inverse = Vec::with_capacity(step.len());
    for change in step.into_iter().rev() {
        match change {
            Change::Row(i, old) => {
                if let Some(row) = games.get_mut(i) {
                    inverse.push(Change::Row(i, std::mem::replace(row, old)));
                }
            }
            Change::Added(i) => {
                if i < games.len() {
                    inverse.push(Change::Removed(i, games.remove(i)));
                }
            }
            Change::Removed(i, game) => {
                games.insert(i.min(games.len()), game);
                inverse.push(Change::Added(i));
            }
        }
    }
    inverse
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> GameData {
        GameData { title_name: name.into(), ..Default::default() }
    }

    #[test]
    fn undo_redo_rows_and_adds() {
        let mut games = vec![named("A")];
        let mut h = History::default();
        let id = egui::Id::unique("cell");

        // Two keystrokes in the same cell are one step.
        let before = games[0].clone();
        games[0].title_name = "AB".into();
        h.record_edit(Some(id), 0, before);
        let before = games[0].clone();
        games[0].title_name = "ABC".into();
        h.record_edit(Some(id), 0, before);

        games.push(named("New"));
        h.record(vec![Change::Added(1)]);

        assert!(h.undo(&mut games));
        assert_eq!(games.len(), 1);
        assert!(h.undo(&mut games));
        assert_eq!(games[0].title_name, "A");
        assert!(!h.undo(&mut games));

        assert!(h.redo(&mut games));
        assert_eq!(games[0].title_name, "ABC");
        assert!(h.redo(&mut games));
        assert_eq!(games[1].title_name, "New");
    }
}
