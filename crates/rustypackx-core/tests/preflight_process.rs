//! Builds a tiny game image, checks the pre-flight plan, then processes it and checks the outcome.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use rustypackx_core::log::Reporter;
use rustypackx_core::preflight::{self, PlanStatus};
use rustypackx_core::repacker::{Repacker, SaveTarget};
use rustypackx_core::{CompressOption, Config, GameData, LogLevel, ProgressInfo, ScrubOption, resources};
use xboxkit::{Progress, builder, xbe};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rustypackx-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_iso(work: &Path, out: &Path) {
    let folder = work.join("game-src");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("default.xbe"), resources::HERMES_XBE).unwrap();
    std::fs::write(folder.join("data.bin"), vec![7u8; 300_000]).unwrap();
    builder::folder_to_iso(&folder, out, 0, &mut Progress::none()).unwrap();
}

#[test]
fn plan_then_process() {
    let root = temp_dir("plan");
    let (input, output) = (root.join("in"), root.join("out"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::create_dir_all(&output).unwrap();
    make_iso(&root, &input.join("game.iso"));
    std::fs::write(input.join("broken.iso"), b"not an image").unwrap();

    let cert = xbe::read_certificate(resources::HERMES_XBE).unwrap();
    let mut games = vec![GameData {
        section: "Main".into(),
        title_id: format!("{:08X}", cert.title_id),
        region: cert.region_string(),
        version: format!("{:08X}", cert.version),
        title_name: "Test Game".into(),
        letter: "T".into(),
        xbe_title: "Test Game".into(),
        folder_name: "Test Game".into(),
        iso_name: "Test Game".into(),
        process: "Y".into(),
        ..Default::default()
    }];
    let config = Config {
        input_path: input.display().to_string(),
        output_path: output.display().to_string(),
        compress_option: CompressOption::Cci,
        scrub_option: ScrubOption::Scrub,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);

    let plan = preflight::plan(&games, &config, None, &mut |_, _| {}, &cancel).unwrap();
    assert_eq!(plan.len(), 2);
    let broken = plan.iter().find(|i| i.input.ends_with("broken.iso")).unwrap();
    assert!(matches!(broken.status, PlanStatus::Problem(_)), "{:?}", broken.status);
    let ready = plan.iter().find(|i| i.input.ends_with("game.iso")).unwrap();
    assert_eq!(ready.status, PlanStatus::Ready);
    assert_eq!(ready.game, Some(0));
    assert_eq!(ready.output.as_deref(), Some(output.join("Test Game").join("Test Game.cci").as_path()));
    assert!(ready.size > 300_000);

    // Unticked games show as skipped.
    games[0].set_process(false);
    let plan2 = preflight::plan(&games, &config, None, &mut |_, _| {}, &cancel).unwrap();
    assert!(plan2.iter().any(|i| i.status == PlanStatus::Skipped));
    games[0].set_process(true);

    let mut last = ProgressInfo::default();
    let mut on_log = |_| {};
    let mut on_progress = |p: &ProgressInfo| last = p.clone();
    let mut reporter = Reporter::new(&mut on_log, &mut on_progress, None);
    let files = vec![ready.input.clone(), broken.input.clone()];
    let outcomes = Repacker::new(&mut reporter, &cancel, None, SaveTarget::None).run_files(&files, &mut games, &config);
    drop(reporter);

    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].level, LogLevel::Completed, "{}", outcomes[0].message);
    assert!(outcomes[0].output_bytes > 0);
    assert_eq!(outcomes[0].output_folder.as_deref(), Some(output.join("Test Game").as_path()));
    assert_eq!(outcomes[1].level, LogLevel::Error);
    assert!(!outcomes[1].message.is_empty());
    assert!(!games[0].is_process(), "processed game is unticked");
    assert_eq!(last.bytes_total, outcomes.iter().map(|o| o.input_bytes).sum::<u64>());

    let _ = std::fs::remove_dir_all(&root);
}
