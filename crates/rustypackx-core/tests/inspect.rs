//! Inspect, verify and CRC on a small built image, before and after processing to CCI.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use rustypackx_core::inspect::{self, output_images};
use rustypackx_core::log::Reporter;
use rustypackx_core::repacker::{Repacker, SaveTarget};
use rustypackx_core::{CompressOption, Config, LogLevel, ProgressInfo, ScrubOption, gamedata, resources};
use xboxkit::{Progress, builder, xbe};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rustypackx-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn inspect_verify_and_crc() {
    let root = temp_dir("inspect");
    let src = root.join("src");
    std::fs::create_dir_all(src.join("media")).unwrap();
    std::fs::write(src.join("default.xbe"), resources::HERMES_XBE).unwrap();
    std::fs::write(src.join("media").join("data.bin"), vec![7u8; 300_000]).unwrap();
    let (input, output) = (root.join("in"), root.join("out"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::create_dir_all(&output).unwrap();
    let iso = input.join("game.iso");
    builder::folder_to_iso(&src, &iso, 0, &mut Progress::none()).unwrap();
    let cancel = AtomicBool::new(false);

    let info = inspect::inspect(&iso).unwrap();
    assert_eq!(info.kind, "ISO");
    assert!(info.problems.is_empty(), "{:?}", info.problems);
    assert!(info.files.iter().any(|(p, s)| p == "media/data.bin" && *s == 300_000), "{:?}", info.files);
    let cert = xbe::read_certificate(resources::HERMES_XBE).unwrap();
    assert_eq!(info.xbe.as_ref().unwrap().title_id, format!("{:08X}", cert.title_id));
    assert_eq!(info.image_bytes(), info.file_bytes());

    // For an unmodified ISO the sector CRC is the file's CRC, which is the list's checksum.
    let report = inspect::verify(&iso, &mut |_| {}, &cancel).unwrap();
    assert!(report.ok());
    let crc = inspect::source_crc(&iso, &mut |_| {}, &cancel).unwrap();
    assert_eq!(report.crc32, crc);
    assert_eq!(crc, crc32fast::hash(&std::fs::read(&iso).unwrap()));

    // Process to CCI, then inspect and verify the output.
    let id = info.xbe.unwrap();
    let mut games = vec![gamedata::suggest_entry("Main", &id.title_id, &id.region, &id.version, "Test Game")];
    let config = Config {
        input_path: input.display().to_string(),
        output_path: output.display().to_string(),
        compress_option: CompressOption::Cci,
        scrub_option: ScrubOption::None,
        ..Default::default()
    };
    let (mut on_log, mut on_progress) = (|_| {}, |_: &ProgressInfo| {});
    let mut reporter = Reporter::new(&mut on_log, &mut on_progress, None);
    let outcomes = Repacker::new(&mut reporter, &cancel, None, SaveTarget::None).run(&mut games, &config);
    drop(reporter);
    assert_eq!(outcomes[0].level, LogLevel::Completed, "{}", outcomes[0].message);
    let images = output_images(outcomes[0].output_folder.as_ref().unwrap());
    assert_eq!(images.len(), 1, "{images:?}");
    let cci = inspect::inspect(&images[0]).unwrap();
    assert_eq!(cci.kind, "CCI");
    let cci_report = inspect::verify(&images[0], &mut |_| {}, &cancel).unwrap();
    assert!(cci_report.ok());
    // Not scrubbed, so the CCI holds the same sectors as the ISO.
    assert_eq!(cci_report.crc32, crc);
    assert!(inspect::source_crc(&images[0], &mut |_| {}, &cancel).is_err(), "CCI CRCs are refused");

    // A corrupted CCI shows unreadable sectors.
    let mut bytes = std::fs::read(&images[0]).unwrap();
    let len = bytes.len();
    bytes[len / 2..len / 2 + 4096].fill(0xFF);
    let broken = root.join("broken.cci");
    std::fs::write(&broken, bytes).unwrap();
    if let Ok(r) = inspect::verify(&broken, &mut |_| {}, &cancel) {
        assert!(r.crc32 != crc, "corruption changes the CRC");
    }

    let _ = std::fs::remove_dir_all(&root);
}
