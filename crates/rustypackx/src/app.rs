//! The main window: game list, filters and configuration.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use egui_extras::{Column, TableBuilder};
use rustypackx_core::clashes::find_clashes;
use rustypackx_core::repacker::{FileOutcome, find_inputs, is_accepted, output_names};
use rustypackx_core::{
    ALL_SECTIONS, CompressOption, Config, GameData, GroupingOption, LogLevel, ScrubOption, gamedata, is_all_sections,
};

use crate::addgame::{AddAction, AddGame};
use crate::cracktro::Cracktro;
use crate::folders::{Folders, Slot};
use crate::history::{Change, History};
use crate::inspector::Inspector;
use crate::jobs::{Job, JobAction, JobKind};
use crate::matrix::CodeRain;
use crate::plan::{PlanAction, PlanCheck};
use crate::search::{Query, RowState, highlight_job};
use crate::taskbar::{Taskbar, TaskbarState};

/// Finished runs kept in the panel's run picker.
const MAX_RUNS: usize = 6;
/// How often the "already in the output" marks may be refreshed while the list changes.
const DONE_REFRESH: Duration = Duration::from_secs(2);
const AMBER: Color32 = Color32::from_rgb(255, 180, 0);

pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0x73, 0x00);
const SPLASH: &[u8] = include_bytes!("../assets/teamresurgent.jpg");
/// Long enough for TEAM MADMEN to finish decoding in the code rain half.
const SPLASH_HOLD: f32 = 3.5;
/// Seconds of rain before TEAM MADMEN starts decoding on the splash.
const SPLASH_TITLE_DELAY: f32 = 0.4;

/// Start-up splash: Team Resurgent on the left half, Team Madmen code rain on the right.
struct Splash {
    texture: egui::TextureHandle,
    start: Instant,
    last: Instant,
    /// Rain sized to the right half; rebuilt if the window size changes.
    rain: Option<(CodeRain, egui::Vec2)>,
}
const SPLASH_FADE: f32 = 1.5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Process,
    TitleId,
    Version,
    Region,
    TitleName,
    Letter,
    XbeTitle,
    FolderName,
    IsoName,
    IsoChecksum,
    Info,
}

impl SortColumn {
    const ALL: [Self; 11] = [
        Self::Process,
        Self::TitleId,
        Self::Version,
        Self::Region,
        Self::TitleName,
        Self::Letter,
        Self::XbeTitle,
        Self::FolderName,
        Self::IsoName,
        Self::IsoChecksum,
        Self::Info,
    ];

    fn key(self, g: &GameData) -> String {
        match self {
            Self::Process => g.process.to_lowercase(),
            Self::TitleId => g.title_id.to_lowercase(),
            Self::Version => g.version.to_lowercase(),
            Self::Region => g.region.to_lowercase(),
            Self::TitleName => g.title_name.to_lowercase(),
            Self::Letter => g.letter.to_lowercase(),
            Self::XbeTitle => g.xbe_title.to_lowercase(),
            Self::FolderName => g.folder_name.to_lowercase(),
            Self::IsoName => g.iso_name.to_lowercase(),
            Self::IsoChecksum => g.iso_checksum.to_lowercase(),
            Self::Info => g.info.to_lowercase(),
        }
    }
}

/// Opens a folder in the system file manager.
pub fn open_folder(path: &std::path::Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(path).spawn();
}

/// What a row's right-click menu asked for.
enum RowAction {
    Tick(bool),
    InvertTick,
    CopyTitleIds,
    CopyRows,
    OpenOutput,
    SelectAll,
    FillCrc,
    Inspect,
}

struct Message {
    title: String,
    text: String,
}

/// Where the list and config are saved (`None`: next to the executable).
#[derive(Default)]
pub struct Files {
    pub list: Option<PathBuf>,
    pub config: Option<PathBuf>,
}

impl Files {
    fn save_list(&self, games: &[GameData]) -> std::io::Result<()> {
        match &self.list {
            Some(path) => gamedata::save_to(path, games),
            None => gamedata::save(games),
        }
    }
}

/// A run waiting for the current one to finish.
struct Queued {
    kind: JobKind,
    files: Option<Vec<PathBuf>>,
    /// Fill CRCs: the list entry of each file.
    targets: Vec<usize>,
}

/// Same game identity (title ID, region, version).
fn same_game(a: &GameData, b: &GameData) -> bool {
    a.title_id == b.title_id && a.region == b.region && a.version == b.version
}

pub struct RustyApp {
    games: Vec<GameData>,
    /// The list as it is in RepackList.json.
    saved: Vec<GameData>,
    dirty: bool,
    dirty_revision: u64,
    history: History,
    load_error: Option<String>,
    sections: Vec<String>,
    config: Config,
    saved_config: Config,
    search: String,
    show_invalid: bool,
    sort: Option<(SortColumn, bool)>,
    selected: HashSet<usize>,
    anchor: Option<usize>,
    /// The current run and recent finished ones.
    runs: Vec<Job>,
    /// Which run the panel shows.
    run_view: usize,
    runs_expanded: bool,
    queue: VecDeque<Queued>,
    plan: Option<PlanCheck>,
    add_game: Option<AddGame>,
    inspectors: Vec<Inspector>,
    /// Entries that get in each other's way, with why; and what they were worked out for.
    clashes: HashMap<usize, String>,
    clash_basis: Option<(u64, String, GroupingOption, bool)>,
    folders: Folders,
    /// Games the last check found in the input, with their files.
    found: HashMap<usize, PathBuf>,
    /// Games whose output folder exists.
    done: HashSet<usize>,
    done_check: Option<Receiver<HashSet<usize>>>,
    /// Output settings the `done` marks were worked out for, and when.
    done_basis: Option<(String, GroupingOption, bool, u64, Instant)>,
    exit_prompt: bool,
    exit_when_idle: bool,
    allow_close: bool,
    shown_dirty_title: Option<bool>,
    files: Files,
    taskbar: Taskbar,
    message: Option<Message>,
    about: Option<Cracktro>,
    splash: Option<Splash>,
}

impl RustyApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let config = Config::load();
        let (games, load_error) = match gamedata::load() {
            Ok(g) => (g, None),
            Err(e) => (Vec::new(), Some(format!("Unable to load RepackList.json: {e}"))),
        };
        Self::with_data(cc, games, load_error, config, Files::default(), true)
    }

    /// The app with a given list and config. `files` says where they are saved.
    pub fn with_data(
        cc: &eframe::CreationContext<'_>,
        games: Vec<GameData>,
        load_error: Option<String>,
        config: Config,
        files: Files,
        show_splash: bool,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let mut visuals = theme.default_visuals();
            visuals.selection.bg_fill = ACCENT;
            visuals.selection.stroke.color = Color32::WHITE;
            visuals.hyperlink_color = Color32::from_rgb(0x40, 0xC0, 0x40);
            ctx.set_visuals_of(theme, visuals);
        }
        // Solid scroll bars: egui's default floating ones stay hidden until hovered, so the
        // sideways scroll of the grid and the config panel is easy to miss.
        ctx.all_styles_mut(|style| style.spacing.scroll = egui::style::ScrollStyle::solid());

        let mut sections: Vec<String> = games.iter().map(|g| g.section.clone()).collect();
        sections.sort();
        sections.dedup();
        sections.insert(0, ALL_SECTIONS.to_string());

        let mut config = config;
        if !sections.iter().any(|s| s.eq_ignore_ascii_case(&config.section)) {
            config.section = ALL_SECTIONS.to_string();
        }

        let sort = cc.storage.and_then(|s| s.get_string("sort")).and_then(|text| {
            let (column, ascending) = text.split_once(':')?;
            Some((*SortColumn::ALL.get(column.parse::<usize>().ok()?)?, ascending == "1"))
        });

        let splash = image::load_from_memory(SPLASH).ok().filter(|_| show_splash).map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
            let now = Instant::now();
            Splash {
                texture: ctx.load_texture("splash", image, egui::TextureOptions::LINEAR),
                start: now,
                last: now,
                rain: None,
            }
        });

        Self {
            saved: games.clone(),
            games,
            dirty: false,
            dirty_revision: 0,
            history: History::default(),
            load_error,
            sections,
            saved_config: config.clone(),
            config,
            search: String::new(),
            show_invalid: false,
            sort,
            selected: HashSet::new(),
            anchor: None,
            runs: Vec::new(),
            run_view: 0,
            runs_expanded: true,
            queue: VecDeque::new(),
            plan: None,
            add_game: None,
            inspectors: Vec::new(),
            clashes: HashMap::new(),
            clash_basis: None,
            folders: Folders::load(cc.storage),
            found: HashMap::new(),
            done: HashSet::new(),
            done_check: None,
            done_basis: None,
            exit_prompt: false,
            exit_when_idle: false,
            allow_close: false,
            shown_dirty_title: None,
            taskbar: Taskbar::new(cc),
            message: None,
            about: None,
            splash,
            files,
        }
    }

    fn section_filter(&self) -> Option<String> {
        (!is_all_sections(&self.config.section)).then(|| self.config.section.clone())
    }

    /// Indices of the games shown in the grid, in display order.
    fn visible(&self) -> Vec<usize> {
        let query = Query::parse(&self.search);
        let section = self.section_filter();
        let mut rows: Vec<usize> = (0..self.games.len())
            .filter(|&i| {
                let game = &self.games[i];
                game.in_section(section.as_deref())
                    && !(self.show_invalid && game.is_valid())
                    && query.matches(game, self.row_state(i))
            })
            .collect();
        if let Some((column, ascending)) = self.sort {
            rows.sort_by_cached_key(|&i| column.key(&self.games[i]));
            if !ascending {
                rows.reverse();
            }
        }
        rows
    }

    fn message(&mut self, title: &str, text: impl Into<String>) {
        self.message = Some(Message { title: title.into(), text: text.into() });
    }

    fn save_config_if_changed(&mut self) {
        if self.config != self.saved_config {
            let _ = match &self.files.config {
                Some(path) => self.config.save_to(path),
                None => self.config.save(),
            };
            self.saved_config = self.config.clone();
        }
    }

    fn row_state(&self, i: usize) -> RowState {
        RowState {
            selected: self.selected.contains(&i),
            found: self.found.contains_key(&i),
            done: self.done.contains(&i),
            clash: self.clashes.contains_key(&i),
        }
    }

    fn busy(&self) -> bool {
        self.runs.iter().any(Job::running)
    }

    /// Starts a run now, or after the current one.
    fn enqueue(&mut self, kind: JobKind, files: Option<Vec<PathBuf>>, ctx: &egui::Context) {
        self.enqueue_for(kind, files, Vec::new(), ctx);
    }

    /// Like [`Self::enqueue`], with the list entry of each file (Fill CRCs).
    fn enqueue_for(&mut self, kind: JobKind, files: Option<Vec<PathBuf>>, targets: Vec<usize>, ctx: &egui::Context) {
        if self.busy() {
            self.queue.push_back(Queued { kind, files, targets });
        } else {
            self.start_job(kind, files, targets, ctx);
        }
    }

    fn start_job(&mut self, kind: JobKind, files: Option<Vec<PathBuf>>, targets: Vec<usize>, ctx: &egui::Context) {
        self.folders.remember(&self.config);
        // Drop the oldest finished runs.
        while self.runs.len() >= MAX_RUNS {
            match self.runs.iter().position(|j| !j.running()) {
                Some(i) => {
                    self.runs.remove(i);
                }
                None => break,
            }
        }
        self.runs.push(Job::start(
            kind,
            self.games.clone(),
            self.config.clone(),
            self.section_filter(),
            files,
            targets,
            ctx.clone(),
        ));
        self.run_view = self.runs.len() - 1;
    }

    /// Process starts with the pre-flight check, of the Input folder or of `files`.
    fn start_process(&mut self, files: Option<Vec<PathBuf>>, ctx: &egui::Context) {
        self.plan =
            Some(PlanCheck::start(self.games.clone(), self.config.clone(), self.section_filter(), files, ctx.clone()));
    }

    /// Changes rows through `f`, recording one undo step for everything that changed.
    fn change_rows(&mut self, indices: impl IntoIterator<Item = usize>, mut f: impl FnMut(&mut GameData)) {
        let mut changes = Vec::new();
        for i in indices {
            let Some(game) = self.games.get_mut(i) else { continue };
            let before = game.clone();
            f(game);
            if *game != before {
                changes.push(Change::Row(i, before));
            }
        }
        self.history.record(changes);
    }

    fn save_list(&mut self) -> bool {
        match self.files.save_list(&self.games) {
            Ok(()) => {
                self.saved = self.games.clone();
                self.dirty = false;
                self.history.touch();
                true
            }
            Err(e) => {
                self.message("Save List", format!("Unable to save RepackList.json: {e}"));
                false
            }
        }
    }

    fn undo(&mut self) {
        self.history.undo(&mut self.games);
        self.selected.retain(|&i| i < self.games.len());
        self.after_list_change();
    }

    fn redo(&mut self) {
        self.history.redo(&mut self.games);
        self.after_list_change();
    }

    /// Entries may have been added or removed: keep the open check and the marks in step.
    fn after_list_change(&mut self) {
        if let Some(plan) = &mut self.plan {
            plan.resync(&self.games);
        }
        let len = self.games.len();
        self.found.retain(|&i, _| i < len);
        self.done.retain(|&i| i < len);
    }

    /// Fill CRCs for these rows: those with no checksum that the last check found an image for.
    fn fill_crcs(&mut self, rows: &[usize], ctx: &egui::Context) {
        let missing: Vec<usize> =
            rows.iter().copied().filter(|&i| self.games.get(i).is_some_and(|g| g.iso_checksum.is_empty())).collect();
        if missing.is_empty() {
            self.message("Fill Missing CRCs", "The selected rows already have ISO checksums.");
            return;
        }
        let (targets, files): (Vec<usize>, Vec<PathBuf>) =
            missing.iter().filter_map(|&i| Some((i, self.found.get(&i)?.clone()))).unzip();
        let unknown = missing.len() - targets.len();
        if targets.is_empty() {
            self.message(
                "Fill Missing CRCs",
                "The checksum is read from the game's image, so it has to be found first: \
                 press Process (or drop the images on the window) to check the input, then try again.",
            );
            return;
        }
        if unknown > 0 {
            self.message(
                "Fill Missing CRCs",
                format!("{unknown} of the rows were not found by the last input check and are skipped."),
            );
        }
        self.enqueue_for(JobKind::FillCrc, Some(files), targets, ctx);
    }

    /// Opens an image in the inspector (or brings its window back).
    fn inspect(&mut self, path: PathBuf, ctx: &egui::Context) {
        if !self.inspectors.iter().any(|i| i.path == path) {
            self.inspectors.push(Inspector::new(path, ctx));
        }
    }

    /// Recomputes clashing entries when the list or the output settings change.
    fn update_clashes(&mut self) {
        let c = &self.config;
        let basis = (self.history.revision, c.output_path.clone(), c.grouping_option, c.uppercase);
        if self.clash_basis.as_ref() != Some(&basis) {
            self.clashes = find_clashes(&self.games, &self.config);
            self.clash_basis = Some(basis);
        }
    }

    /// A game finished processing: untick it, and record that in RepackList.json without
    /// writing any unsaved edits.
    fn apply_outcome(&mut self, outcome: &FileOutcome) {
        let (LogLevel::Completed, Some(i)) = (outcome.level, outcome.game) else { return };
        if let Some(game) = self.games.get_mut(i) {
            game.set_process(false);
        }
        if let (Some(saved), Some(game)) = (self.saved.get_mut(i), self.games.get(i))
            && same_game(saved, game)
        {
            saved.set_process(false);
            if let Err(e) = self.files.save_list(&self.saved) {
                self.message("Process", format!("Unable to update RepackList.json: {e}"));
            }
        }
        self.done.insert(i);
        self.history.touch();
    }

    /// Scan Output's result: take its tick changes as one undoable step.
    fn apply_scan(&mut self, updated: Vec<GameData>) {
        let changes: Vec<(usize, String)> = updated
            .into_iter()
            .enumerate()
            .filter(|(i, new)| self.games.get(*i).is_some_and(|g| same_game(g, new) && g.process != new.process))
            .map(|(i, new)| (i, new.process))
            .collect();
        let mut values = changes.iter().map(|(_, p)| p.clone());
        self.change_rows(changes.iter().map(|(i, _)| *i).collect::<Vec<_>>(), |g| {
            if let Some(p) = values.next() {
                g.process = p;
            }
        });
    }

    /// Takes in run progress and results, starts queued runs. Every frame.
    fn update_runs(&mut self, ctx: &egui::Context) {
        let mut finished = false;
        let mut outcomes = Vec::new();
        let mut scans = Vec::new();
        let mut crcs: Vec<(usize, String)> = Vec::new();
        for job in &mut self.runs {
            job.pump();
            outcomes.extend(job.take_new_outcomes());
            crcs.extend(job.take_new_crcs());
            if let Some(updated) = job.take_result() {
                scans.push(updated);
            }
            finished |= job.take_finished();
        }
        for outcome in &outcomes {
            self.apply_outcome(outcome);
        }
        for updated in scans {
            self.apply_scan(updated);
        }
        if !crcs.is_empty() {
            // All checksums that arrived this frame are one undo step.
            let mut changes = Vec::new();
            for (i, crc) in &crcs {
                let i = *i;
                if let Some(game) = self.games.get_mut(i) {
                    changes.push(Change::Row(i, game.clone()));
                    game.iso_checksum = crc.clone();
                }
            }
            self.history.record(changes);
        }
        if finished {
            self.done_basis = None;
            if !ctx.input(|i| i.focused) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
        }
        if !self.busy()
            && !self.exit_when_idle
            && let Some(next) = self.queue.pop_front()
        {
            self.start_job(next.kind, next.files, next.targets, ctx);
        }

        let state = match (self.runs.iter().find(|j| j.running()), self.runs.get(self.run_view), &self.plan) {
            (Some(job), _, _) => job.taskbar_state(),
            (None, Some(job), _) => job.taskbar_state(),
            (None, None, Some(plan)) if plan.checking() => TaskbarState::Busy,
            _ => TaskbarState::None,
        };
        self.taskbar.set(state);
    }

    /// Refreshes which games already have an output folder, in the background.
    fn update_done(&mut self) {
        if let Some(rx) = &self.done_check
            && let Ok(done) = rx.try_recv()
        {
            self.done = done;
            self.done_check = None;
        }
        let c = &self.config;
        let stale = match &self.done_basis {
            None => true,
            Some((out, grouping, upper, revision, at)) => {
                *out != c.output_path
                    || *grouping != c.grouping_option
                    || *upper != c.uppercase
                    || (*revision != self.history.revision && at.elapsed() > DONE_REFRESH)
            }
        };
        if !stale || self.done_check.is_some() {
            return;
        }
        self.done_basis =
            Some((c.output_path.clone(), c.grouping_option, c.uppercase, self.history.revision, Instant::now()));
        if c.output_path.is_empty() {
            self.done.clear();
            return;
        }
        let (games, config) = (self.games.clone(), self.config.clone());
        let (tx, rx) = channel();
        self.done_check = Some(rx);
        std::thread::spawn(move || {
            let done = games
                .iter()
                .enumerate()
                .filter(|(_, g)| output_names(g, &config).is_ok_and(|n| n.folder.is_dir()))
                .map(|(i, _)| i)
                .collect();
            let _ = tx.send(done);
        });
    }

    /// Folders and files dropped on the window.
    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect()
        });
        if dropped.is_empty() || self.plan.is_some() || self.add_game.is_some() {
            return;
        }
        if let [folder] = dropped.as_slice()
            && folder.is_dir()
        {
            self.config.input_path = folder.display().to_string();
            return;
        }
        // Shift + drop: inspect the images instead of processing them.
        if ctx.input(|i| i.modifiers.shift) {
            for path in dropped.into_iter().filter(|p| {
                matches!(
                    p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
                    Some("iso" | "cci")
                )
            }) {
                self.inspect(path, ctx);
            }
            return;
        }
        let mut files = Vec::new();
        for path in dropped {
            if path.is_dir() {
                files.extend(find_inputs(&path, self.config.recurse_input));
            } else if is_accepted(&path) {
                files.push(path);
            }
        }
        if files.is_empty() {
            self.message("Drop", "None of the dropped files are images (.iso, .cci) or archives (.zip, .rar, .7z).");
        } else {
            self.start_process(Some(files), ctx);
        }
    }

    fn drop_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| i.raw.hovered_files.len());
        if hovering == 0 {
            return;
        }
        let screen = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop-overlay")));
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(170));
        painter.rect_stroke(screen.shrink(12.0), 12.0, egui::Stroke::new(3.0, ACCENT), egui::StrokeKind::Inside);
        let text = if hovering == 1 {
            "Drop a folder to make it the Input folder,\nor an image / archive to check it for processing\n(hold Shift to inspect it instead)"
        } else {
            "Drop to check these files for processing"
        };
        painter.text(
            screen.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(24.0),
            Color32::WHITE,
        );
    }

    fn apply_row_action(&mut self, action: RowAction, rows: &[usize], ctx: &egui::Context) {
        let mut targets: Vec<usize> = rows.iter().copied().filter(|i| self.selected.contains(i)).collect();
        if targets.is_empty() {
            targets = self.anchor.into_iter().collect();
        }
        match action {
            RowAction::Tick(on) => self.change_rows(targets, |g| g.set_process(on)),
            RowAction::InvertTick => self.change_rows(targets, |g| {
                let on = !g.is_process();
                g.set_process(on);
            }),
            RowAction::CopyTitleIds => {
                let ids: Vec<&str> = targets.iter().map(|&i| self.games[i].title_id.as_str()).collect();
                ctx.copy_text(ids.join("\n"));
            }
            RowAction::CopyRows => {
                let lines: Vec<String> = targets
                    .iter()
                    .map(|&i| {
                        let g = &self.games[i];
                        [
                            &g.title_id,
                            &g.version,
                            &g.region,
                            &g.title_name,
                            &g.letter,
                            &g.xbe_title,
                            &g.folder_name,
                            &g.iso_name,
                            &g.iso_checksum,
                        ]
                        .map(|s| s.as_str())
                        .join("\t")
                    })
                    .collect();
                ctx.copy_text(lines.join("\n"));
            }
            RowAction::OpenOutput => {
                if let Some(&i) = targets.first()
                    && let Ok(names) = output_names(&self.games[i], &self.config)
                {
                    let folder =
                        if names.folder.is_dir() { names.folder } else { self.config.output_path.clone().into() };
                    open_folder(&folder);
                }
            }
            RowAction::SelectAll => self.selected.extend(rows),
            RowAction::FillCrc => self.fill_crcs(&targets, ctx),
            RowAction::Inspect => {
                if let Some(path) = targets.first().and_then(|i| self.found.get(i)).cloned() {
                    self.inspect(path, ctx);
                }
            }
        }
    }

    fn open_image_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) =
            rfd::FileDialog::new().set_title("Open Image").add_filter("Xbox images", &["iso", "cci"]).pick_file()
        {
            self.inspect(path, ctx);
        }
    }

    fn export_selected(&mut self) {
        if self.selected.is_empty() {
            self.message("Export Selected", "Select one or more rows first.");
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .set_title("Save Selected")
            .set_file_name("Repackinator-Export.txt")
            .add_filter("Text", &["txt"])
            .save_file()
        else {
            return;
        };
        let pad = |s: &str, n: usize| format!("{s:<n$}");
        let mut text = [
            pad("Title ID", 8),
            pad("Title Name", 40),
            pad("Version", 8),
            pad("Region", 30),
            pad("Letter", 6),
            pad("XBE Title", 40),
            pad("Folder Name", 42),
            pad("ISO Name", 36),
            pad("ISO Checksum", 8),
        ]
        .join(" : ");
        text.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
        for &i in self.visible().iter().filter(|i| self.selected.contains(i)) {
            let g = &self.games[i];
            text.push_str(
                &[
                    pad(&g.title_id, 8),
                    pad(&g.title_name, 40),
                    pad(&g.version, 8),
                    pad(&g.region, 30),
                    pad(&g.letter, 6),
                    pad(&g.xbe_title, 40),
                    pad(&g.folder_name, 42),
                    pad(&g.iso_name, 36),
                    pad(&g.iso_checksum, 8),
                ]
                .join(" : "),
            );
            text.push_str(if cfg!(windows) { "\r\n" } else { "\n" });
        }
        match std::fs::write(&path, text) {
            Ok(()) => self.message("Export Selected", "Game data selection has been saved."),
            Err(e) => self.message("Export Selected", format!("Unable to save: {e}")),
        }
    }

    fn set_process_for_visible(&mut self, mode: &str) {
        let rows = self.visible();
        self.change_rows(rows, |game| {
            let value = match mode {
                "Enable" => true,
                "Disable" => false,
                _ => !game.is_process(),
            };
            game.set_process(value);
        });
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.add_enabled(self.dirty, egui::Button::new("Save List").shortcut_text("Ctrl+S")).clicked() {
                    self.save_list();
                    ui.close();
                }
                if ui.add(egui::Button::new("Open Image...").shortcut_text("Ctrl+O")).clicked() {
                    self.open_image_dialog(ui.ctx());
                    ui.close();
                }
                if ui.button("Export Selected...").clicked() {
                    self.export_selected();
                    ui.close();
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui.add_enabled(self.history.can_undo(), egui::Button::new("Undo").shortcut_text("Ctrl+Z")).clicked()
                {
                    self.undo();
                    ui.close();
                }
                if ui.add_enabled(self.history.can_redo(), egui::Button::new("Redo").shortcut_text("Ctrl+Y")).clicked()
                {
                    self.redo();
                    ui.close();
                }
                ui.separator();
                if ui.add(egui::Button::new("Select All Shown").shortcut_text("Ctrl+A")).clicked() {
                    let rows = self.visible();
                    self.selected.extend(rows);
                    ui.close();
                }
                if ui.add(egui::Button::new("Clear Selection").shortcut_text("Esc")).clicked() {
                    self.selected.clear();
                    ui.close();
                }
                ui.separator();
                if ui
                    .button("Fill Missing CRCs for Selection")
                    .on_hover_text("Work out the ISO checksum of selected rows from the images the last check found")
                    .clicked()
                {
                    let rows: Vec<usize> = self.selected.iter().copied().collect();
                    let ctx = ui.ctx().clone();
                    self.fill_crcs(&rows, &ctx);
                    ui.close();
                }
                if ui
                    .button(format!("Show Clashes ({})", self.clashes.len()))
                    .on_hover_text("Entries with the same XBE identity, or ticked entries sharing an output folder")
                    .clicked()
                {
                    self.search = "is:clash".into();
                    ui.close();
                }
            });
            ui.menu_button("Process Options", |ui| {
                for (label, mode) in [
                    ("Enable Process for Filtered Rows", "Enable"),
                    ("Disable Process for Filtered Rows", "Disable"),
                    ("Invert Process for Filtered Rows", "Invert"),
                ] {
                    if ui.button(label).clicked() {
                        self.set_process_for_visible(mode);
                        ui.close();
                    }
                }
            });
        });
    }

    fn filters(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("List");
            egui::ComboBox::from_id_salt("section").width(150.0).selected_text(self.config.section.clone()).show_ui(
                ui,
                |ui| {
                    for section in &self.sections {
                        ui.selectable_value(&mut self.config.section, section.clone(), section);
                    }
                },
            );
            ui.add_space(8.0);
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .desired_width((ui.available_width() - 480.0).clamp(160.0, 360.0))
                    .hint_text("🔍 Search all columns   e.g.  halo region:usa is:ticked"),
            );
            let search = search.on_hover_text(
                "Every word must match somewhere in the row.\n\
                 Limit a word to one column with id:, title:, region:, version:, letter:, xbe:, folder:, iso:, crc:, list:, info:\n\
                 Filter by state with is:ticked, is:unticked, is:invalid, is:selected, is:found, is:done\n\
                 Ctrl+F jumps here, Esc clears it.",
            );
            if ui.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::F))) {
                ui.memory_mut(|m| m.request_focus(search.id));
            }
            if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.search.clear();
            }
            if !self.search.is_empty() && ui.small_button("✖").on_hover_text("Clear search").clicked() {
                self.search.clear();
            }
            ui.checkbox(&mut self.show_invalid, "Show Invalid");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let section = self.section_filter();
                let in_list = self.games.iter().filter(|g| g.in_section(section.as_deref())).count();
                let ticked = self.games.iter().filter(|g| g.in_section(section.as_deref()) && g.is_process()).count();
                let shown = self.visible().len();
                let mut text = format!(
                    "{} of {} shown  ·  {} selected  ·  {} ticked",
                    group_digits(shown),
                    group_digits(in_list),
                    group_digits(self.selected.len()),
                    group_digits(ticked)
                );
                if !self.found.is_empty() {
                    text.push_str(&format!("  ·  {} found", group_digits(self.found.len())));
                }
                ui.add(egui::Label::new(RichText::new(text).weak()).truncate());
                if !self.clashes.is_empty()
                    && ui
                        .link(RichText::new(format!("⚠ {} clashes", group_digits(self.clashes.len()))).color(AMBER))
                        .on_hover_text("Show entries that get in each other's way")
                        .clicked()
                {
                    self.search = "is:clash".into();
                }
            });
        });
    }

    fn header_button(&mut self, ui: &mut egui::Ui, label: &str, column: SortColumn) {
        let arrow = match self.sort {
            Some((c, true)) if c == column => " ⏶",
            Some((c, false)) if c == column => " ⏷",
            _ => "",
        };
        if ui.add(egui::Button::new(RichText::new(format!("{label}{arrow}")).strong()).frame(false)).clicked() {
            self.sort = match self.sort {
                Some((c, true)) if c == column => Some((column, false)),
                Some((c, false)) if c == column => None,
                _ => Some((column, true)),
            };
        }
    }

    fn game_table(&mut self, ui: &mut egui::Ui) {
        let rows = self.visible();
        let text_height = egui::TextStyle::Body.resolve(ui.style()).size + 6.0;
        let warn = Color32::from_rgb(0xFF, 0x40, 0x40);
        let mut clicked: Option<(usize, egui::Modifiers)> = None;
        let mut secondary: Option<usize> = None;
        let mut row_action: Option<RowAction> = None;
        let terms = Query::parse(&self.search).highlights();
        let font = egui::TextStyle::Body.resolve(ui.style());
        let text_color = ui.visuals().text_color();
        let mark = if ui.visuals().dark_mode {
            Color32::from_rgba_unmultiplied(0, 160, 40, 110)
        } else {
            Color32::from_rgba_unmultiplied(120, 230, 120, 160)
        };
        let label = |ui: &mut egui::Ui, text: &str| {
            ui.label(highlight_job(text, &terms, font.clone(), text_color, mark));
        };
        let selection_count = self.selected.len();
        // Only typing is merged into one undo step; clicks (ticks) each get their own.
        let focus = if ui.ctx().text_edit_focused() { ui.ctx().memory(|m| m.focused()) } else { None };
        let mut edits: Vec<(usize, GameData)> = Vec::new();
        let dark = ui.visuals().dark_mode;
        let found_color = Color32::from_rgb(80, 170, 255);
        let done_color = if dark { Color32::from_rgb(64, 255, 64) } else { Color32::from_rgb(0, 140, 0) };

        let headers: [(&str, SortColumn); 11] = [
            ("Process", SortColumn::Process),
            ("Title ID", SortColumn::TitleId),
            ("Version", SortColumn::Version),
            ("Region", SortColumn::Region),
            ("Title Name", SortColumn::TitleName),
            ("Letter", SortColumn::Letter),
            ("XBE Title", SortColumn::XbeTitle),
            ("Folder Name", SortColumn::FolderName),
            ("ISO Name", SortColumn::IsoName),
            ("ISO Checksum", SortColumn::IsoChecksum),
            ("Info", SortColumn::Info),
        ];

        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
            // Fill the frame, and scroll sideways when the columns are wider than the window.
            egui::ScrollArea::horizontal().id_salt("games-scroll").auto_shrink([false, false]).show(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt("games")
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::exact(60.0))
                    .column(Column::exact(46.0))
                    .column(Column::initial(75.0))
                    .column(Column::initial(75.0))
                    .column(Column::initial(65.0))
                    .column(Column::initial(230.0).clip(true))
                    .column(Column::initial(45.0))
                    .column(Column::initial(260.0).clip(true))
                    .column(Column::initial(260.0).clip(true))
                    .column(Column::initial(230.0).clip(true))
                    .column(Column::initial(95.0))
                    .column(Column::remainder().at_least(160.0).clip(true))
                    .min_scrolled_height(0.0)
                    .header(text_height + 4.0, |mut header| {
                        let mut headers = headers.into_iter();
                        if let Some((label, column)) = headers.next() {
                            header.col(|ui| self.header_button(ui, label, column));
                        }
                        header.col(|ui| {
                            ui.label("").on_hover_text("⏺ found in the input folder · ✔ already in the output folder · ⚠ clashes with another entry");
                        });
                        for (label, column) in headers {
                            header.col(|ui| self.header_button(ui, label, column));
                        }
                    })
                    .body(|body| {
                        body.rows(text_height, rows.len(), |mut row| {
                            let index = rows[row.index()];
                            row.set_selected(self.selected.contains(&index));
                            let game = &mut self.games[index];
                            let before = game.clone();
                            let edit = |ui: &mut egui::Ui, value: &mut String, color: Color32| {
                                let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
                                    let job = highlight_job(buf.as_str(), &terms, font.clone(), color, mark);
                                    ui.ctx().fonts_mut(|f| f.layout_job(job))
                                };
                                ui.add(
                                    egui::TextEdit::singleline(value)
                                        .frame(egui::Frame::NONE)
                                        .desired_width(f32::INFINITY)
                                        .layouter(&mut layouter),
                                )
                            };
                            row.col(|ui| {
                                let mut process = game.is_process();
                                let tick = ui.checkbox(&mut process, "");
                                // A name for screen readers (and the UI tests).
                                tick.widget_info(|| {
                                    egui::WidgetInfo::selected(egui::accesskit::Role::CheckBox, true, process, "Tick for processing")
                                });
                                if tick.changed() {
                                    game.set_process(process);
                                }
                            });
                            row.col(|ui| {
                                if let Some(file) = self.found.get(&index) {
                                    ui.label(RichText::new("⏺").color(found_color))
                                        .on_hover_text(format!("Found in the input: {}", file.display()));
                                }
                                if let Some(why) = self.clashes.get(&index) {
                                    ui.label(RichText::new("⚠").color(AMBER)).on_hover_text(why);
                                }
                                if self.done.contains(&index) {
                                    ui.label(RichText::new("✔").color(done_color))
                                        .on_hover_text("Already in the output folder");
                                }
                            });
                            row.col(|ui| label(ui, &game.title_id));
                            row.col(|ui| label(ui, &game.version));
                            row.col(|ui| label(ui, &game.region));
                            row.col(|ui| {
                                edit(ui, &mut game.title_name, text_color);
                            });
                            row.col(|ui| {
                                edit(ui, &mut game.letter, text_color);
                            });
                            let valid =
                                [game.is_valid_xbe_title(), game.is_valid_folder_name(), game.is_valid_iso_name()];
                            let mut name_cells = Vec::new();
                            for (field, ok) in
                                [&mut game.xbe_title, &mut game.folder_name, &mut game.iso_name].into_iter().zip(valid)
                            {
                                row.col(|ui| {
                                    name_cells.push(edit(ui, field, if ok { text_color } else { warn }));
                                });
                            }
                            // Hovering the names shows where Process will write this game.
                            if name_cells.iter().any(egui::Response::hovered) {
                                let preview = match output_names(game, &self.config) {
                                    Ok(names) => format!("Output: {}", names.image_path(&self.config).display()),
                                    Err(e) => format!("Cannot process: {e}"),
                                };
                                for cell in name_cells {
                                    cell.on_hover_text(&preview);
                                }
                            }
                            row.col(|ui| label(ui, &game.iso_checksum));
                            row.col(|ui| {
                                if game.info.starts_with("http") {
                                    ui.hyperlink(&game.info);
                                } else {
                                    label(ui, &game.info);
                                }
                            });
                            if *game != before {
                                edits.push((index, before));
                            }
                            let response = row.response();
                            if response.clicked() {
                                clicked = Some((index, ui_modifiers(&response)));
                            }
                            if response.secondary_clicked() {
                                secondary = Some(index);
                            }
                            let found_here = self.found.get(&index).is_some_and(|p| {
                                matches!(
                                    p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
                                    Some("iso" | "cci")
                                )
                            });
                            response.context_menu(|ui| {
                                let n = selection_count.max(1);
                                let rows_text = if n == 1 { "row".to_string() } else { format!("{n} rows") };
                                for (text, action) in [
                                    (format!("☑ Tick {rows_text} for processing"), RowAction::Tick(true)),
                                    (format!("☐ Untick {rows_text}"), RowAction::Tick(false)),
                                    (format!("🔁 Invert ticks on {rows_text}"), RowAction::InvertTick),
                                ] {
                                    if ui.button(text).clicked() {
                                        row_action = Some(action);
                                    }
                                }
                                ui.separator();
                                if ui.button("Copy Title ID").clicked() {
                                    row_action = Some(RowAction::CopyTitleIds);
                                }
                                if ui.button("Copy Rows (tab separated)").clicked() {
                                    row_action = Some(RowAction::CopyRows);
                                }
                                if ui.button("📂 Open Output Folder").clicked() {
                                    row_action = Some(RowAction::OpenOutput);
                                }
                                ui.separator();
                                if ui.button("Select All Shown (Ctrl+A)").clicked() {
                                    row_action = Some(RowAction::SelectAll);
                                }
                                ui.separator();
                                if ui.button("Fill Missing CRCs").clicked() {
                                    row_action = Some(RowAction::FillCrc);
                                }
                                if found_here && ui.button("🔍 Inspect Image").clicked() {
                                    row_action = Some(RowAction::Inspect);
                                }
                            });
                        });
                    });
            });
        });

        for (index, before) in edits {
            self.history.record_edit(focus, index, before);
        }
        // Right-clicking outside the selection selects just that row, like a file manager.
        if let Some(index) = secondary
            && !self.selected.contains(&index)
        {
            self.selected.clear();
            self.selected.insert(index);
            self.anchor = Some(index);
        }
        let ctx = ui.ctx().clone();
        if let Some(action) = row_action {
            self.apply_row_action(action, &rows, &ctx);
        }
        // Grid shortcuts, while no text field has the keyboard.
        if !ctx.text_edit_focused() && self.plan.is_none() && self.add_game.is_none() && !self.exit_prompt {
            let (select_all, clear, toggle) = ctx.input_mut(|i| {
                (
                    i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A)),
                    i.key_pressed(egui::Key::Escape),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Space),
                )
            });
            if select_all {
                self.selected.extend(&rows);
            }
            if clear {
                self.selected.clear();
            }
            if toggle && !self.selected.is_empty() {
                self.apply_row_action(RowAction::InvertTick, &rows, &ctx);
            }
        }

        if let Some((index, modifiers)) = clicked {
            if modifiers.shift
                && let Some(anchor) = self.anchor
            {
                let a = rows.iter().position(|&r| r == anchor);
                let b = rows.iter().position(|&r| r == index);
                if let (Some(a), Some(b)) = (a, b) {
                    if !modifiers.command {
                        self.selected.clear();
                    }
                    self.selected.extend(&rows[a.min(b)..=a.max(b)]);
                }
            } else if modifiers.command {
                if !self.selected.remove(&index) {
                    self.selected.insert(index);
                }
                self.anchor = Some(index);
            } else {
                self.selected.clear();
                self.selected.insert(index);
                self.anchor = Some(index);
            }
        }
    }

    fn config_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Config").strong());
        ui.add_space(4.0);
        let compact = ui.ctx().content_rect().width() < 1300.0;
        egui::Frame::group(ui.style()).stroke(egui::Stroke::new(2.0, ACCENT)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Scroll sideways rather than cut off the folder fields in a narrow window.
            egui::ScrollArea::horizontal().id_salt("config-scroll").auto_shrink([false, true]).show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let c = &mut self.config;
                    egui::Grid::new("options").num_columns(2).spacing([20.0, 8.0]).min_col_width(160.0).show(
                        ui,
                        |ui| {
                            ui.label("Grouping Option");
                            egui::ComboBox::from_id_salt("grouping")
                                .width(150.0)
                                .selected_text(c.grouping_option.label())
                                .show_ui(ui, |ui| {
                                    for g in GroupingOption::ALL {
                                        ui.selectable_value(&mut c.grouping_option, g, g.label());
                                    }
                                });
                            ui.end_row();
                            ui.label("Compress Option");
                            egui::ComboBox::from_id_salt("compress")
                                .width(150.0)
                                .selected_text(c.compress_option.label())
                                .show_ui(ui, |ui| {
                                    for o in CompressOption::ALL {
                                        ui.selectable_value(&mut c.compress_option, o, o.label());
                                    }
                                });
                            ui.end_row();
                            ui.label("Scrub Option");
                            egui::ComboBox::from_id_salt("scrub")
                                .width(150.0)
                                .selected_text(c.scrub_option.label())
                                .show_ui(ui, |ui| {
                                    for o in ScrubOption::ALL {
                                        ui.selectable_value(&mut c.scrub_option, o, o.label());
                                    }
                                });
                            ui.end_row();
                            ui.label("Use Uppercase");
                            ui.checkbox(&mut c.uppercase, "");
                            ui.end_row();
                            ui.label("Traverse Input Subdirs");
                            ui.checkbox(&mut c.recurse_input, "");
                            ui.end_row();
                            ui.label("Do Not Split ISO");
                            ui.checkbox(&mut c.no_split, "");
                            ui.end_row();
                        },
                    );
                    ui.add_space(30.0);
                    let folders = &mut self.folders;
                    egui::Grid::new("folders").num_columns(2).spacing([20.0, 8.0]).min_col_width(160.0).show(
                        ui,
                        |ui| {
                            for slot in Slot::ALL {
                                folders.row(ui, slot, c, compact);
                            }
                        },
                    );
                });
            });
        });
        ui.add_space(8.0);
        let mut credits_below = false;
        ui.horizontal(|ui| {
            let save = if self.dirty {
                egui::Button::new(RichText::new("💾 Save List").strong().color(Color32::BLACK)).fill(AMBER)
            } else {
                egui::Button::new("💾 Save List")
            };
            if ui.add_enabled(self.dirty, save).on_hover_text("Save the game list (Ctrl+S)").clicked() {
                self.save_list();
            }
            if self.dirty {
                let text = if compact { "⏺" } else { "⏺ Unsaved changes" };
                ui.label(RichText::new(text).color(AMBER)).on_hover_text("The game list has unsaved changes");
            }
            if ui.button("Export Selected").clicked() {
                self.export_selected();
            }
            let ctx = ui.ctx().clone();
            let queue_hint = if self.busy() { " (queued after the current run)" } else { "" };
            if ui.button("Scan Output").on_hover_text(format!("Untick games already in the output{queue_hint}")).clicked() {
                self.enqueue(JobKind::Scan, None, &ctx);
            }
            if ui
                .button("Attach Update")
                .on_hover_text(format!("Rewrite the attach files in the output{queue_hint}"))
                .clicked()
            {
                self.enqueue(JobKind::AttachUpdate, None, &ctx);
            }
            let process = egui::Button::new(RichText::new("▶ Process").strong()).fill(ACCENT);
            if ui
                .add(process)
                .on_hover_text(
                    "Check the input folder, then process the ticked games (Ctrl+P). You can also drop files on the window.",
                )
                .clicked()
            {
                self.start_process(None, &ctx);
            }
            // The credits sit at the right, or on their own line when the window is too narrow.
            credits_below = ui.available_width() < 330.0;
            if !credits_below {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(credits_text(ui))).clicked() {
                        self.about = Some(Cracktro::new(ui.ctx()));
                    }
                });
            }
        });
        if credits_below {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if ui.add(egui::Button::new(credits_text(ui))).clicked() {
                    self.about = Some(Cracktro::new(ui.ctx()));
                }
            });
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let modal = self.plan.is_some() || self.add_game.is_some() || self.exit_prompt || self.message.is_some();
        let shortcut = |m, k| egui::KeyboardShortcut::new(m, k);
        if ctx.input_mut(|i| i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND, egui::Key::S))) && self.dirty {
            self.save_list();
        }
        if modal {
            return;
        }
        if ctx.input_mut(|i| i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND, egui::Key::P))) {
            self.start_process(None, ctx);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND, egui::Key::O))) {
            self.open_image_dialog(ctx);
        }
        if ctx.text_edit_focused() {
            return;
        }
        let (undo, redo) = ctx.input_mut(|i| {
            // Check Ctrl+Shift+Z first: Ctrl+Z would also match it.
            let redo = i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::Z))
                || i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND, egui::Key::Y));
            let undo = i.consume_shortcut(&shortcut(egui::Modifiers::COMMAND, egui::Key::Z));
            (undo, redo)
        });
        if undo {
            self.undo();
        }
        if redo {
            self.redo();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let busy = self.busy();
        if let Some(plan) = &mut self.plan {
            let action = if self.add_game.is_some() { PlanAction::None } else { plan.ui(ctx, &self.games, busy) };
            if !plan.checking() {
                self.found = plan.found().into_iter().collect();
            }
            match action {
                PlanAction::None => {}
                PlanAction::Close => self.plan = None,
                PlanAction::Tick(indices) => self.change_rows(indices, |g| g.set_process(true)),
                PlanAction::AddGame(identity, input) => {
                    let section = self
                        .section_filter()
                        .or_else(|| self.sections.iter().find(|s| !is_all_sections(s)).cloned())
                        .unwrap_or_else(|| "Main".into());
                    let sections = self.sections.iter().filter(|s| !is_all_sections(s)).cloned().collect();
                    self.add_game = Some(AddGame::new(identity, &section, sections, input));
                }
                PlanAction::Process(files) => {
                    self.plan = None;
                    self.enqueue(JobKind::Process, Some(files), ctx);
                }
            }
        }

        if let Some(form) = &mut self.add_game {
            match form.ui(ctx) {
                AddAction::None => {}
                AddAction::Cancel => self.add_game = None,
                AddAction::Add(entry, identity, crc_from) => {
                    self.add_game = None;
                    if !self.sections.iter().any(|s| s.eq_ignore_ascii_case(&entry.section)) {
                        self.sections.push(entry.section.clone());
                        self.sections[1..].sort();
                    }
                    self.games.push(*entry);
                    let index = self.games.len() - 1;
                    self.history.record(vec![Change::Added(index)]);
                    if let Some(plan) = &mut self.plan {
                        plan.assign(&identity, index, &self.games);
                    }
                    if let Some(file) = crc_from {
                        self.enqueue_for(JobKind::FillCrc, Some(vec![file]), vec![index], ctx);
                    }
                }
            }
        }

        let games = &self.games;
        self.inspectors.retain_mut(|inspector| inspector.ui(ctx, games));

        if self.exit_prompt {
            self.exit_dialog(ctx);
        }

        if let Some(message) = &self.message {
            let mut close = false;
            egui::Modal::new(egui::Id::unique("message")).show(ctx, |ui| {
                ui.set_min_width(300.0);
                ui.heading(&message.title);
                ui.add_space(8.0);
                ui.label(&message.text);
                ui.add_space(12.0);
                close = ui.button("OK").clicked();
            });
            if close {
                self.message = None;
            }
        }

        if let Some(about) = &mut self.about
            && !about.ui(ctx)
        {
            self.about = None;
        }
    }

    /// Asks before closing with unsaved list changes or a run going.
    fn exit_dialog(&mut self, ctx: &egui::Context) {
        let busy = self.busy();
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("exit")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Exit RustyPackX?");
            ui.add_space(6.0);
            if self.dirty {
                ui.label("The game list has unsaved changes.");
            }
            if busy {
                ui.label("A run is in progress. It will be cancelled, and the app closes once it has stopped.");
            }
            if !self.queue.is_empty() {
                ui.label(format!("{} queued run(s) will not start.", self.queue.len()));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if self.dirty
                    && ui.add(egui::Button::new(RichText::new("Save and Exit").strong()).fill(ACCENT)).clicked()
                {
                    choice = Some(true);
                }
                let exit = if self.dirty { "Exit without Saving" } else { "Exit" };
                if ui.button(exit).clicked() {
                    choice = Some(false);
                }
                if ui.button("Cancel").clicked() {
                    self.exit_prompt = false;
                }
            });
        });
        let Some(save) = choice else { return };
        self.exit_prompt = false;
        if save && !self.save_list() {
            return;
        }
        self.queue.clear();
        self.runs.iter().for_each(Job::cancel);
        self.exit_when_idle = true;
    }

    /// The docked run panel: picker, status, progress and (expanded) the log.
    fn runs_panel(&mut self, ui: &mut egui::Ui) {
        let mut close = None;
        let mut retry = None;
        let mut unqueue = None;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let arrow = if self.runs_expanded { "⏷" } else { "⏶" };
            if ui.button(arrow).on_hover_text(if self.runs_expanded { "Shrink" } else { "Show the log" }).clicked() {
                self.runs_expanded = !self.runs_expanded;
            }
            if self.runs.len() > 1 {
                let titles: Vec<String> = self
                    .runs
                    .iter()
                    .enumerate()
                    .map(|(i, j)| {
                        format!("{}. {}{}", i + 1, j.kind.title(), if j.running() { " (running)" } else { "" })
                    })
                    .collect();
                egui::ComboBox::from_id_salt("run-picker")
                    .selected_text(titles.get(self.run_view).cloned().unwrap_or_default())
                    .show_ui(ui, |ui| {
                        for (i, title) in titles.iter().enumerate() {
                            ui.selectable_value(&mut self.run_view, i, title);
                        }
                    });
            }
            if let Some(job) = self.runs.get(self.run_view) {
                if self.runs.len() <= 1 {
                    ui.strong(job.kind.title());
                }
                if job.running() {
                    ui.add(egui::ProgressBar::new(job.fraction()).desired_width(180.0).fill(ACCENT).show_percentage());
                    ui.label(job.status_line());
                } else {
                    ui.label(RichText::new(job.status_line()).weak());
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(job) = self.runs.get(self.run_view) {
                    match job.stop_label() {
                        Some(label) => {
                            if ui.add_enabled(label == "Cancel", egui::Button::new(label)).clicked() {
                                job.cancel();
                            }
                        }
                        None => {
                            if ui.button("✖ Close").clicked() {
                                close = Some(self.run_view);
                            }
                        }
                    }
                }
                for (i, queued) in self.queue.iter().enumerate().rev() {
                    let text = match &queued.files {
                        Some(f) => format!("{} ({} files)", queued.kind.title(), f.len()),
                        None => queued.kind.title().to_string(),
                    };
                    if ui.small_button(format!("{text} ✖")).on_hover_text("Queued; click to remove").clicked() {
                        unqueue = Some(i);
                    }
                }
                if !self.queue.is_empty() {
                    ui.label(RichText::new("Up next:").weak());
                }
            });
        });
        if self.runs_expanded
            && let Some(job) = self.runs.get_mut(self.run_view)
        {
            ui.separator();
            match job.body_ui(ui) {
                JobAction::None => {}
                JobAction::Retry(files) => retry = Some((JobKind::Process, files)),
                JobAction::Verify(files) => retry = Some((JobKind::Verify, files)),
            }
        }
        if let Some(i) = unqueue {
            self.queue.remove(i);
        }
        if let Some(i) = close {
            self.runs.remove(i);
            self.run_view = self.runs.len().saturating_sub(1);
        }
        if let Some((kind, files)) = retry {
            let ctx = ui.ctx().clone();
            self.enqueue(kind, Some(files), &ctx);
        }
    }

    /// Split start-up splash (Team Resurgent | Team Madmen code rain), faded out over the main window.
    fn splash(&mut self, ctx: &egui::Context) {
        let Some(splash) = &mut self.splash else {
            return;
        };
        let now = Instant::now();
        let dt = now.duration_since(splash.last).as_secs_f32().min(0.1);
        splash.last = now;
        let t = now.duration_since(splash.start).as_secs_f32();
        let alpha = if t < SPLASH_HOLD { 1.0 } else { 1.0 - ((t - SPLASH_HOLD) / SPLASH_FADE).min(1.0) };
        if alpha <= 0.0 {
            self.splash = None;
            return;
        }
        let screen = ctx.content_rect();
        let response = egui::Area::new(egui::Id::unique("splash"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, response) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                let bg = ctx.global_style().visuals.panel_fill;
                let (left, right) = rect.split_left_right_at_fraction(0.5);
                ui.painter().rect_filled(left, 0.0, bg.gamma_multiply(alpha));
                ui.painter().rect_filled(right, 0.0, Color32::BLACK.gamma_multiply(alpha));

                let side = 600.0f32.min(left.width() - 40.0).min(left.height() - 40.0).max(0.0);
                let image_rect = egui::Rect::from_center_size(left.center(), egui::vec2(side, side));
                ui.painter().image(
                    splash.texture.id(),
                    image_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE.gamma_multiply(alpha),
                );

                let size = right.size();
                if splash.rain.as_ref().is_none_or(|(_, s)| *s != size) {
                    let seed = splash.start.elapsed().as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15;
                    let rain = CodeRain::new(ctx, size.x, size.y, seed).with_title_delay(SPLASH_TITLE_DELAY);
                    splash.rain = Some((rain, size));
                }
                if let Some((rain, _)) = &mut splash.rain {
                    rain.update(dt);
                    rain.paint(&ui.painter().with_clip_rect(right), right.min, size.x, size.y, alpha);
                }
                // Thin green seam between the two halves.
                ui.painter().vline(
                    right.min.x,
                    right.y_range(),
                    egui::Stroke::new(2.0, Color32::from_rgb(0, 160, 50).gamma_multiply(alpha)),
                );
                response
            })
            .inner;
        if response.clicked() {
            self.splash = None;
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

/// Two-line credit for the About button: the original author, then the Rust port in Matrix green.
fn credits_text(ui: &egui::Ui) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let body = egui::TextStyle::Button.resolve(ui.style());
    job.append(
        "Originally coded by EqUiNoX - Team Resurgent
",
        0.0,
        egui::TextFormat { font_id: body.clone(), color: ui.visuals().text_color(), ..Default::default() },
    );
    let green = if ui.visuals().dark_mode { Color32::from_rgb(0, 255, 70) } else { Color32::from_rgb(0, 130, 40) };
    job.append(
        "Rust port by MadMerlyn",
        0.0,
        egui::TextFormat { font_id: egui::FontId::monospace(body.size), color: green, ..Default::default() },
    );
    job.halign = egui::Align::Center;
    job
}

/// 12345 -> "12,345"
fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn ui_modifiers(response: &egui::Response) -> egui::Modifiers {
    response.ctx.input(|i| i.modifiers)
}

impl eframe::App for RustyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_runs(&ctx);
        self.update_done();
        self.update_clashes();
        if self.history.revision != self.dirty_revision {
            self.dirty_revision = self.history.revision;
            self.dirty = self.games != self.saved;
        }
        if self.shown_dirty_title != Some(self.dirty) {
            self.shown_dirty_title = Some(self.dirty);
            let mark = if self.dirty { " *" } else { "" };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                "RustyPackX V{}{mark}",
                rustypackx_core::VERSION
            )));
        }

        // Closing: ask first if there is unsaved work or a run going; close once runs stop.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if (self.dirty && !self.exit_when_idle) || self.busy() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if !self.exit_when_idle {
                    self.exit_prompt = true;
                }
            } else {
                self.allow_close = true;
            }
        }
        if self.exit_when_idle && !self.busy() && !self.allow_close {
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        self.shortcuts(&ctx);
        self.handle_drops(&ctx);

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        egui::Panel::bottom("config").resizable(false).show(ui, |ui| self.config_panel(ui));
        if !self.runs.is_empty() || !self.queue.is_empty() {
            if self.runs_expanded {
                egui::Panel::bottom("runs")
                    .resizable(true)
                    .default_size(300.0)
                    .min_size(160.0)
                    .show(ui, |ui| self.runs_panel(ui));
            } else {
                egui::Panel::bottom("runs-small").resizable(false).show(ui, |ui| self.runs_panel(ui));
            }
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(error) = &self.load_error {
                ui.colored_label(Color32::from_rgb(0xFF, 0x40, 0x40), error);
            }
            self.filters(ui);
            ui.add_space(6.0);
            self.game_table(ui);
        });
        self.dialogs(&ctx);
        self.drop_overlay(&ctx);
        self.splash(&ctx);
        self.save_config_if_changed();
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let sort = self
            .sort
            .and_then(|(column, ascending)| {
                let index = SortColumn::ALL.iter().position(|&c| c == column)?;
                Some(format!("{index}:{}", if ascending { 1 } else { 0 }))
            })
            .unwrap_or_default();
        storage.set_string("sort", sort);
        self.folders.save(storage);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_grouped() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(1024), "1,024");
        assert_eq!(group_digits(1234567), "1,234,567");
    }
}

#[cfg(test)]
mod ui_tests;
