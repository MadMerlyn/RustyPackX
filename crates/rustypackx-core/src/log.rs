use chrono::{DateTime, Local};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    None,
    Info,
    Completed,
    Skipped,
    Warning,
    NotFound,
    Error,
    Done,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Info => "Info",
            Self::Completed => "Completed",
            Self::Skipped => "Skipped",
            Self::Warning => "Warning",
            Self::NotFound => "NotFound",
            Self::Error => "Error",
            Self::Done => "Done",
        }
    }
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct LogMessage {
    pub time: DateTime<Local>,
    pub level: LogLevel,
    pub message: String,
}

impl LogMessage {
    pub fn new(level: LogLevel, message: impl Into<String>) -> Self {
        Self { time: Local::now(), level, message: message.into() }
    }

    pub fn time_string(&self) -> String {
        self.time.format("%H:%M:%S").to_string()
    }

    /// `HH:mm:ss Level - message\n`, or a bare newline for blank separator entries.
    pub fn to_log_format(&self) -> String {
        if self.level == LogLevel::None {
            return "\n".into();
        }
        format!("{} {} - {}\n", self.time_string(), self.level, self.message)
    }
}

/// Two-level progress: overall (1) and current item (2).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressInfo {
    pub progress1: f32,
    pub progress1_text: String,
    pub progress2: f32,
    pub progress2_text: String,
    /// Input bytes worked through so far, across the whole run (0 when not tracked).
    pub bytes_done: u64,
    /// Total input bytes for the run (0 when not tracked).
    pub bytes_total: u64,
}

/// Routes log messages and progress to the caller (and optionally a log file).
pub struct Reporter<'a> {
    log: &'a mut dyn FnMut(LogMessage),
    progress_sink: &'a mut dyn FnMut(&ProgressInfo),
    log_file: Option<std::path::PathBuf>,
    pub progress: ProgressInfo,
    /// Bytes before the current item, and the current item's size, for `bytes_done`.
    item: (u64, u64),
}

impl<'a> Reporter<'a> {
    /// `log_file` is truncated now and appended to with every message.
    pub fn new(
        log: &'a mut dyn FnMut(LogMessage),
        progress: &'a mut dyn FnMut(&ProgressInfo),
        log_file: Option<std::path::PathBuf>,
    ) -> Self {
        if let Some(path) = &log_file {
            let _ = std::fs::remove_file(path);
        }
        Self { log, progress_sink: progress, log_file, progress: ProgressInfo::default(), item: (0, 0) }
    }

    pub fn log(&mut self, level: LogLevel, message: impl Into<String>) {
        let message = LogMessage::new(level, message);
        if let Some(path) = &self.log_file {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = f.write_all(message.to_log_format().as_bytes());
            }
        }
        (self.log)(message);
    }

    pub fn blank(&mut self) {
        self.log(LogLevel::None, "");
    }

    pub fn send(&mut self) {
        (self.progress_sink)(&self.progress);
    }

    pub fn set_overall(&mut self, value: f32, text: impl Into<String>) {
        self.progress.progress1 = value;
        self.progress.progress1_text = text.into();
        self.send();
    }

    /// Starts byte tracking for an item of `size` bytes that begins `base` bytes into the run.
    pub fn begin_item(&mut self, base: u64, size: u64) {
        self.item = (base, size);
        self.progress.bytes_done = base;
    }

    pub fn set_current(&mut self, value: f32, text: impl Into<String>) {
        let (base, size) = self.item;
        let done = base + (size as f64 * value.clamp(0.0, 1.0) as f64) as u64;
        // Archives run two passes (extract, convert); never let the byte count go backwards.
        self.progress.bytes_done = self.progress.bytes_done.max(done);
        self.progress.progress2 = value;
        self.progress.progress2_text = text.into();
        self.send();
    }
}
