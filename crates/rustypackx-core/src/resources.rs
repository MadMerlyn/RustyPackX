//! Files embedded in the executables.

/// Cerbios "hermes" attach XBE.
pub const HERMES_XBE: &[u8] = include_bytes!("../resources/hermes.xbe");
/// Attach XBE with the trainer menu, used when a matching `.etm` trainer is found.
pub const HERMES_MENU_XBE: &[u8] = include_bytes!("../resources/hermes-menu.xbe");
/// The built-in game database, written next to the executable on first run.
pub const REPACK_LIST: &[u8] = include_bytes!("../resources/RepackList.json");
