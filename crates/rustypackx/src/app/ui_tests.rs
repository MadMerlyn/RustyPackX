//! Drives the real app with egui_kittest (no window): the main flows end to end.
//!
//! Screenshot comparisons are opt-in, because GPU rendering differs between machines:
//! `cargo test -p rustypackx -- --ignored` compares against `tests/snapshots`, and
//! `UPDATE_SNAPSHOTS=1` rewrites them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rustypackx_core::{Config, GameData, gamedata, resources};
use xboxkit::{Progress, builder, xbe};

use super::{Files, RustyApp};

struct Fixture {
    root: PathBuf,
    input: PathBuf,
    output: PathBuf,
    iso: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        Self::at(std::env::temp_dir().join(format!("rustypackx-ui-{name}-{}", std::process::id())))
    }

    fn at(root: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&root);
        let (input, output, src) = (root.join("in"), root.join("out"), root.join("src"));
        for dir in [&input, &output, &src] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(src.join("default.xbe"), resources::HERMES_XBE).unwrap();
        std::fs::write(src.join("data.bin"), vec![9u8; 200_000]).unwrap();
        let iso = input.join("game.iso");
        builder::folder_to_iso(&src, &iso, 0, &mut Progress::none()).unwrap();
        let _ = crate::jobs::LOG_DIR.set(std::env::temp_dir().join("rustypackx-ui-logs"));
        let _ = std::fs::create_dir_all(std::env::temp_dir().join("rustypackx-ui-logs"));
        Self { root, input, output, iso }
    }

    fn config(&self) -> Config {
        Config { output_path: self.output.display().to_string(), ..Default::default() }
    }

    fn files(&self) -> Files {
        Files { list: Some(self.root.join("RepackList.json")), config: Some(self.root.join("config.json")) }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn harness(games: Vec<GameData>, config: Config, files: Files) -> Harness<'static, RustyApp> {
    Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        // TODO: label the config combos, folder fields and grid tick boxes for screen readers.
        .with_accessibility_check(false)
        .build_eframe(move |cc| RustyApp::with_data(cc, games, None, config, files, false))
}

/// Steps until `done` holds, letting background threads work. Panics after 30 s.
fn wait_for(harness: &mut Harness<'_, RustyApp>, what: &str, done: impl Fn(&RustyApp) -> bool) {
    let start = Instant::now();
    while !done(harness.state()) {
        assert!(start.elapsed() < Duration::from_secs(30), "timed out waiting for: {what}");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.step();
    harness.step();
}

#[derive(Debug)]
struct TestFile(PathBuf);

impl egui::DroppedFile for TestFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

fn drop_files(harness: &mut Harness<'_, RustyApp>, files: &[&Path], shift: bool) {
    if shift {
        harness.event(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    }
    for f in files {
        harness.input_mut().dropped_files.push(Arc::new(TestFile(f.to_path_buf())));
    }
    harness.step();
    if shift {
        harness.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    }
    harness.step();
}

fn idle(app: &RustyApp) -> bool {
    !app.busy() && app.queue.is_empty()
}

#[test]
fn drop_add_to_list_process_save_undo_and_exit() {
    let fx = Fixture::new("flow");
    let mut harness = harness(Vec::new(), fx.config(), fx.files());
    harness.step();

    // Drop the image: the check finds it, but it is not in the (empty) list.
    drop_files(&mut harness, &[&fx.iso], false);
    wait_for(&mut harness, "the check", |app| app.plan.as_ref().is_some_and(|p| !p.checking()));
    harness.get_by_label("➕ Add to list").click();
    harness.step();
    harness.step();

    // The form is pre-filled from the XBE; add it (and work out its checksum).
    harness.get_by_label("Add and tick for processing").click();
    harness.step();
    assert_eq!(harness.state().games.len(), 1);
    assert!(harness.state().games[0].is_process());
    let cert = xbe::read_certificate(resources::HERMES_XBE).unwrap();
    assert_eq!(harness.state().games[0].title_id, format!("{:08X}", cert.title_id));
    wait_for(&mut harness, "the checksum", idle);
    let crc = format!("{:08X}", crc32fast_hash(&fx.iso));
    assert_eq!(harness.state().games[0].iso_checksum, crc);
    assert!(harness.state().dirty);

    // The check now says Ready; process it.
    harness.get_by_label("Process 1 file").click();
    harness.step();
    wait_for(&mut harness, "processing", idle);
    let app = harness.state();
    assert!(app.plan.is_none());
    assert!(!app.games[0].is_process(), "processed games are unticked");
    let folder = fx.output.join(&app.games[0].folder_name);
    assert!(folder.join("default.xbe").is_file(), "output written to {}", folder.display());
    assert!(app.done.contains(&0));
    assert!(harness.query_all_by_label_contains("1 completed").count() >= 1);

    // Save, then undo the checksum and the add, then redo.
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    harness.step();
    assert!(!harness.state().dirty);
    let saved = gamedata::load_from(&fx.root.join("RepackList.json")).unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].iso_checksum, crc);

    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.step();
    assert!(harness.state().games[0].iso_checksum.is_empty());
    assert!(harness.state().dirty);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.step();
    assert!(harness.state().games.is_empty());
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Y);
    harness.step();
    assert_eq!(harness.state().games.len(), 1);

    // Closing with unsaved changes asks first.
    harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    harness.step();
    harness.step();
    assert!(harness.state().exit_prompt);
    assert!(!harness.state().allow_close);
    harness.get_by_label("Exit without Saving").click();
    harness.step();
    harness.step();
    assert!(harness.state().allow_close);
}

#[test]
fn undoing_an_add_unmatches_the_file_in_the_open_check() {
    let fx = Fixture::new("resync");
    let mut harness = harness(Vec::new(), fx.config(), fx.files());
    harness.step();
    drop_files(&mut harness, &[&fx.iso], false);
    wait_for(&mut harness, "the check", |app| app.plan.as_ref().is_some_and(|p| !p.checking()));
    harness.get_by_label("➕ Add to list").click();
    harness.step();
    harness.step();
    // Leave the checksum out to keep this quick.
    harness.get_by_label_contains("Work out its ISO checksum").click();
    harness.step();
    harness.get_by_label("Add and tick for processing").click();
    harness.step();
    harness.step();
    assert!(harness.query_by_label("Process 1 file").is_some());

    // The check dialog is modal, so Ctrl+Z and the Edit menu are blocked while it is open; the
    // re-matching is a safeguard, exercised here directly.
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.step();
    assert_eq!(harness.state().games.len(), 1, "undo is blocked while the dialog is open");
    harness.state_mut().undo();
    harness.step();
    harness.step();
    assert!(harness.state().games.is_empty());
    assert!(harness.query_by_label("Process 1 file").is_none(), "the file is no longer matched");
    assert!(harness.query_by_label("➕ Add to list").is_some());
}

#[test]
fn ticking_twice_is_two_undo_steps() {
    let fx = Fixture::new("ticks");
    let game = gamedata::suggest_entry("Main", "4D530001", "USA", "00000001", "Some Game");
    let mut harness = harness(vec![game], fx.config(), fx.files());
    harness.step();
    let tick = |h: &mut Harness<'_, RustyApp>| {
        h.get_by_label("Tick for processing").click();
        h.step();
        h.step();
    };
    assert!(harness.state().games[0].is_process());
    tick(&mut harness);
    assert!(!harness.state().games[0].is_process());
    tick(&mut harness);
    assert!(harness.state().games[0].is_process());
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.step();
    assert!(!harness.state().games[0].is_process(), "one undo reverts only the last tick");
}

#[test]
fn shift_drop_inspects_and_verifies() {
    let fx = Fixture::new("inspect");
    let mut harness = harness(Vec::new(), fx.config(), fx.files());
    harness.step();
    drop_files(&mut harness, &[&fx.iso], true);
    assert!(harness.state().plan.is_none(), "Shift+drop inspects instead of checking");
    wait_for(&mut harness, "the inspector", |app| !app.inspectors.is_empty());
    let start = Instant::now();
    while harness.query_by_label("✔ Verify").is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "inspector never loaded");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.get_by_label("Files (2)");
    harness.get_by_label("✔ Verify").click();
    let start = Instant::now();
    while harness.query_by_label_contains("sectors read").is_none() {
        assert!(start.elapsed() < Duration::from_secs(30), "verify never finished");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.get_by_label(&format!("{:08X}", crc32fast_hash(&fx.iso)));
}

#[test]
fn clashes_are_marked_and_filterable() {
    let fx = Fixture::new("clashes");
    let a = gamedata::suggest_entry("Main", "4D530001", "USA", "00000001", "First");
    let b = gamedata::suggest_entry("Main", "4D530001", "USA", "00000001", "Second");
    let c = gamedata::suggest_entry("Main", "4D530002", "USA", "00000001", "Third");
    let mut harness = harness(vec![a, b, c], fx.config(), fx.files());
    harness.step();
    harness.step();
    assert_eq!(harness.state().clashes.len(), 2);
    harness.get_by_label("⚠ 2 clashes").click();
    harness.step();
    assert_eq!(harness.state().search, "is:clash");
    assert_eq!(harness.state().visible(), vec![0, 1]);
}

#[test]
fn folder_fields_explain_problems() {
    let fx = Fixture::new("folders");
    let mut config = fx.config();
    config.input_path = fx.output.display().to_string();
    let mut harness = harness(Vec::new(), config, fx.files());
    harness.step();
    harness.get_by_label("⚠ Same as the Output folder.");
    harness.state_mut().config.input_path = fx.root.join("missing").display().to_string();
    harness.step();
    harness.get_by_label("⚠ Folder does not exist.");
    let _ = &fx.input;
}

#[test]
#[ignore = "screenshots differ between GPUs; run with --ignored"]
fn snapshots() {
    // A fixed path: it shows in the Output folder field.
    let fx = Fixture::at(std::env::temp_dir().join("rustypackx-ui-snapshots"));
    let mut games: Vec<GameData> = (0..10)
        .map(|i| gamedata::suggest_entry("Main", &format!("4D53{i:04X}"), "USA", "00000001", &format!("Game {i}")))
        .collect();
    // Two entries with the same XBE identity, to show the clash mark.
    games.push(gamedata::suggest_entry("Main", "4D530001", "USA", "00000001", "Game 1 (Alt)"));
    let (config, files) = (fx.config(), fx.files());
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1400.0, 900.0))
        .with_accessibility_check(false)
        .wgpu()
        .build_eframe(move |cc| RustyApp::with_data(cc, games, None, config, files, false));
    harness.step();
    harness.step();
    harness.snapshot("1_main_window");

    drop_files(&mut harness, &[&fx.iso], false);
    wait_for(&mut harness, "the check", |app| app.plan.as_ref().is_some_and(|p| !p.checking()));
    harness.snapshot("2_check_not_in_list");
    harness.get_by_label("➕ Add to list").click();
    harness.step();
    harness.step();
    harness.snapshot("3_add_to_list");
    harness.get_by_label_contains("Work out its ISO checksum").click();
    harness.get_by_label("Add and tick for processing").click();
    harness.step();
    harness.step();
    harness.snapshot("4_check_ready");
    harness.get_by_label("Process 1 file").click();
    harness.step();
    wait_for(&mut harness, "processing", idle);
    mask_clock_times(&mut harness);
    harness.snapshot("5_run_summary");

    drop_files(&mut harness, &[&fx.iso], true);
    let start = Instant::now();
    while harness.query_by_label("✔ Verify").is_none() {
        assert!(start.elapsed() < Duration::from_secs(30));
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.get_by_label("✔ Verify").click();
    while harness.query_by_label_contains("sectors read").is_none() {
        assert!(start.elapsed() < Duration::from_secs(30));
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    harness.step();
    mask_clock_times(&mut harness);
    // The test image stores its build time, so its CRC changes every run.
    let crc = harness.get_by_label(&format!("{:08X}", crc32fast_hash(&fx.iso))).rect();
    harness.mask(crc.expand(2.0));
    harness.snapshot("6_inspector");
}

/// Log times (`17:53:10`) change every run: cover them in the snapshots.
fn mask_clock_times(harness: &mut Harness<'_, RustyApp>) {
    let is_time = |l: &str| {
        let b = l.as_bytes();
        l.len() == 8 && b[2] == b':' && b[5] == b':' && l.chars().filter(char::is_ascii_digit).count() == 6
    };
    let rects: Vec<egui::Rect> = harness
        .query_all(
            egui_kittest::kittest::By::new()
                .predicate(move |n| n.label().or_else(|| n.value()).is_some_and(|l| is_time(&l))),
        )
        .map(|n| n.rect())
        .collect();
    for rect in rects {
        harness.mask(rect.expand(2.0));
    }
}

fn crc32fast_hash(path: &Path) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&std::fs::read(path).unwrap());
    hasher.finalize()
}

/// Every non-ASCII character in the UI code must be drawable with the app's fonts; otherwise it
/// shows as an empty box. (The cracktro and code rain load their own fonts.)
#[test]
fn every_ui_symbol_has_a_glyph() {
    let sources = [
        ("app.rs", include_str!("../app.rs")),
        ("jobs.rs", include_str!("../jobs.rs")),
        ("plan.rs", include_str!("../plan.rs")),
        ("addgame.rs", include_str!("../addgame.rs")),
        ("folders.rs", include_str!("../folders.rs")),
        ("inspector.rs", include_str!("../inspector.rs")),
        ("search.rs", include_str!("../search.rs")),
    ];
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
    let mut missing = Vec::new();
    for (file, source) in sources {
        for (n, line) in source.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for c in code.chars().filter(|c| !c.is_ascii()) {
                let ok = ctx.fonts_mut(|f| {
                    f.has_glyph(&egui::FontId::proportional(14.0), c) && f.has_glyph(&egui::FontId::monospace(14.0), c)
                });
                if !ok {
                    missing.push(format!("{c:?} (U+{:04X}) at {file}:{}", c as u32, n + 1));
                }
            }
        }
    }
    missing.dedup();
    assert!(missing.is_empty(), "characters the fonts cannot draw:\n{}", missing.join("\n"));
}

/// Shrinking the window must not strand anything off the right edge: the grid and the config
/// panel stay inside the window and scroll sideways to reach the rest.
#[test]
fn narrow_window_keeps_everything_reachable() {
    let fx = Fixture::new("narrow");
    let games: Vec<GameData> = (0..10)
        .map(|i| gamedata::suggest_entry("Main", &format!("4D53{i:04X}"), "USA", "00000001", &format!("Game {i}")))
        .collect();
    let mut harness = harness(games, fx.config(), fx.files());
    harness.step();
    harness.set_size(egui::vec2(820.0, 560.0));
    for _ in 0..3 {
        harness.step();
    }
    let width = 820.0;
    let off_screen = |h: &Harness<'_, RustyApp>, label: &str| {
        h.get_all_by_label(label).filter(|n| n.rect().max.x > width + 0.5).count()
    };
    assert!(off_screen(&harness, "...") > 0, "the folder buttons start out of view");
    assert!(harness.get_by_label("ISO Checksum").rect().min.x > width, "the last columns start out of view");

    // Scroll the grid and the config panel all the way right.
    for y in [150.0, 400.0] {
        harness.hover_at(egui::pos2(400.0, y));
        harness.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(-3000.0, 0.0),
            phase: egui::TouchPhase::Move,
            modifiers: Default::default(),
            source: egui::MouseWheelSource::Wheel,
        });
        harness.step();
    }
    for _ in 0..30 {
        harness.step();
    }
    assert_eq!(off_screen(&harness, "..."), 0, "every folder button can be scrolled into view");
    let checksum = harness.get_by_label("ISO Checksum").rect();
    assert!(checksum.max.x <= width, "the last columns can be scrolled into view: {checksum:?}");
    // The credits button stays on screen.
    assert!(harness.get_by_label_contains("Rust port by MadMerlyn").rect().max.x <= width + 0.5);
}
