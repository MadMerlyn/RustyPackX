//! Packs a small folder, converts it to ISO and CCI with a tiny split point, and checks the split
//! slices mount back to exactly the original sectors.

use std::path::{Path, PathBuf};

use xboxkit::convert::{self, ProcessingOptions};
use xboxkit::{Container, Progress, SECTOR_SIZE, builder};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xboxkit-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(dir: &Path) -> PathBuf {
    let folder = dir.join("game");
    std::fs::create_dir_all(folder.join("media")).unwrap();
    std::fs::write(folder.join("default.xbe"), vec![0x58u8; 50_000]).unwrap();
    // Pseudo-random data so LZ4 cannot shrink everything to nothing.
    let mut seed = 0x1234_5678u32;
    let noise: Vec<u8> = (0..600_000)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    std::fs::write(folder.join("media").join("noise.bin"), noise).unwrap();
    let iso = dir.join("game.iso");
    builder::folder_to_iso(&folder, &iso, 0, &mut Progress::none()).unwrap();
    iso
}

fn all_sectors(path: &Path) -> Vec<u8> {
    let mut container = Container::open(path).unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; SECTOR_SIZE];
    for sector in 0..container.total_sectors() {
        assert!(container.read_sector(sector, &mut buf).unwrap(), "sector {sector} unreadable");
        out.extend_from_slice(&buf);
    }
    out
}

fn slices(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    found.sort();
    found
}

#[test]
fn split_cci_and_iso_round_trip() {
    let dir = temp_dir("split");
    let iso = fixture(&dir);
    let original = all_sectors(&iso);
    let split = 256 * 1024;

    for ext in ["cci", "iso"] {
        let out_dir = dir.join(format!("out-{ext}"));
        std::fs::create_dir_all(&out_dir).unwrap();
        let output = out_dir.join(format!("game.{ext}"));
        let mut source = Container::open(&iso).unwrap();
        if ext == "cci" {
            convert::convert_to_cci(&mut source, ProcessingOptions::default(), &output, split, &mut Progress::none())
        } else {
            convert::convert_to_iso(&mut source, ProcessingOptions::default(), &output, split, &mut Progress::none())
        }
        .unwrap();

        let parts = slices(&out_dir, ext);
        assert!(parts.len() > 1, "{ext}: expected several slices, got {parts:?}");
        for part in &parts {
            let len = std::fs::metadata(part).unwrap().len();
            assert!(len <= split, "{ext}: {} is {len} bytes, over the split point", part.display());
        }
        assert_eq!(all_sectors(&parts[0]), original, "{ext}: split image differs from the source");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
