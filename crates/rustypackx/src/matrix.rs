//! Team Madmen "digital rain": falling glyph columns with TEAM MADMEN decoding out of the noise.

use std::sync::OnceLock;

use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, pos2, vec2};

const FAMILY: &str = "matrix";
const TITLE: &str = "TEAM MADMEN";
const CELL: f32 = 16.0;
/// Seconds of rain before the title starts decoding.
const TITLE_DELAY: f32 = 2.0;
/// Seconds between title letters locking in.
const TITLE_STAGGER: f32 = 0.22;

static KATAKANA_FONT: OnceLock<bool> = OnceLock::new();

/// Fonts that carry half-width katakana, in order of preference.
fn katakana_font_candidates() -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    if cfg!(windows) {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        for f in ["YuGothR.ttc", "meiryo.ttc", "msgothic.ttc"] {
            paths.push(std::path::Path::new(&windir).join("Fonts").join(f));
        }
    } else if cfg!(target_os = "macos") {
        paths.push("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc".into());
        paths.push("/System/Library/Fonts/Hiragino Sans GB.ttc".into());
    } else {
        for p in [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        ] {
            paths.push(p.into());
        }
    }
    paths
}

/// Registers a katakana font as the `matrix` family once. Returns whether one was found.
fn ensure_katakana_font(ctx: &egui::Context) -> bool {
    *KATAKANA_FONT.get_or_init(|| {
        let Some(bytes) = katakana_font_candidates().into_iter().find_map(|p| std::fs::read(p).ok()) else {
            return false;
        };
        ctx.add_font(egui::FontInsert::new(
            "matrix-katakana",
            egui::FontData::from_owned(bytes),
            vec![egui::epaint::text::InsertFontFamily {
                family: FontFamily::Name(FAMILY.into()),
                priority: egui::FontPriority::Highest,
            }],
        ));
        true
    })
}

struct Column {
    /// Row of the leading glyph (may be above the screen).
    head: f32,
    /// Rows per second.
    speed: f32,
    /// Trail length in rows.
    trail: f32,
}

pub struct CodeRain {
    columns: Vec<Column>,
    rows: usize,
    grid: Vec<char>,
    glyphs: Vec<char>,
    font: FontId,
    time: f32,
    /// When each title letter stops flickering, relative to the start of the rain.
    title_lock: Vec<f32>,
    title_noise: Vec<char>,
    /// Seconds of rain before the title starts decoding.
    title_delay: f32,
    seed: u64,
}

impl CodeRain {
    pub fn new(ctx: &egui::Context, width: f32, height: f32, seed: u64) -> Self {
        let katakana = ensure_katakana_font(ctx);
        let mut glyphs: Vec<char> = "0123456789".chars().collect();
        if katakana {
            glyphs.extend((0xFF66..=0xFF9D).filter_map(char::from_u32));
        } else {
            glyphs.extend("ABCDEFGHIJKLMNOPQRSTUVWXYZ:.=*+-<>|".chars());
        }
        let family = if katakana { FontFamily::Name(FAMILY.into()) } else { FontFamily::Monospace };
        let cols = (width / CELL).ceil() as usize;
        let rows = (height / CELL).ceil() as usize;
        let mut rain = Self {
            columns: Vec::with_capacity(cols),
            rows,
            grid: Vec::new(),
            glyphs,
            font: FontId::new(CELL - 2.0, family),
            time: 0.0,
            title_lock: Vec::new(),
            title_noise: vec![' '; TITLE.chars().count()],
            title_delay: TITLE_DELAY,
            seed: seed | 1,
        };
        rain.grid = (0..cols * rows).map(|_| rain.random_glyph()).collect();
        for _ in 0..cols {
            let column = rain.new_column(true);
            rain.columns.push(column);
        }
        let stagger: Vec<f32> =
            (0..TITLE.chars().count()).map(|i| TITLE_DELAY + i as f32 * TITLE_STAGGER + rain.unit() * 0.5).collect();
        rain.title_lock = stagger;
        rain
    }

    /// Starts decoding the title after `delay` seconds instead of the default.
    pub fn with_title_delay(mut self, delay: f32) -> Self {
        let shift = delay - self.title_delay;
        for lock in &mut self.title_lock {
            *lock += shift;
        }
        self.title_delay = delay;
        self
    }

    fn next(&mut self) -> u64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed
    }

    fn unit(&mut self) -> f32 {
        (self.next() % 1_000_000) as f32 / 1_000_000.0
    }

    fn random_glyph(&mut self) -> char {
        let i = (self.next() % self.glyphs.len() as u64) as usize;
        self.glyphs[i]
    }

    fn new_column(&mut self, initial: bool) -> Column {
        let rows = self.rows as f32;
        let head = if initial { self.unit() * rows * 1.5 - rows * 0.5 } else { -self.unit() * rows * 0.6 };
        Column { head, speed: 6.0 + self.unit() * 18.0, trail: 6.0 + self.unit() * 18.0 }
    }

    pub fn update(&mut self, dt: f32) {
        self.time += dt;
        for i in 0..self.columns.len() {
            self.columns[i].head += self.columns[i].speed * dt;
            if self.columns[i].head - self.columns[i].trail > self.rows as f32 {
                self.columns[i] = self.new_column(false);
            }
        }
        // Glyphs flicker: re-roll a share of cells each frame.
        let changes = ((self.grid.len() as f32) * dt * 1.5).ceil() as usize;
        for _ in 0..changes {
            let cell = (self.next() % self.grid.len() as u64) as usize;
            self.grid[cell] = self.random_glyph();
        }
        for i in 0..self.title_noise.len() {
            self.title_noise[i] = self.random_glyph();
        }
    }

    /// Paints the rain into a `width` x `height` area at `origin`, with overall `alpha`.
    pub fn paint(&self, painter: &egui::Painter, origin: Pos2, width: f32, height: f32, alpha: f32) {
        let fade = |c: Color32| c.gamma_multiply(alpha);
        for (x, column) in self.columns.iter().enumerate() {
            let first = (column.head - column.trail).floor().max(0.0) as usize;
            let last = (column.head.floor() as isize).min(self.rows as isize - 1);
            if last < 0 {
                continue;
            }
            for row in first..=last as usize {
                let distance = column.head - row as f32;
                let colour = if distance < 1.0 {
                    Color32::from_rgb(210, 255, 210)
                } else {
                    let b = (1.0 - distance / column.trail).clamp(0.0, 1.0);
                    Color32::from_rgb(0, (90.0 + 165.0 * b) as u8, (30.0 + 40.0 * b) as u8).gamma_multiply(b.powf(0.7))
                };
                let glyph = self.grid[row * self.columns.len() + x];
                let pos = origin + vec2(x as f32 * CELL + CELL / 2.0, row as f32 * CELL);
                painter.text(pos, egui::Align2::CENTER_TOP, glyph, self.font.clone(), fade(colour));
            }
        }
        self.paint_title(painter, origin, width, height, alpha);
    }

    fn paint_title(&self, painter: &egui::Painter, origin: Pos2, width: f32, height: f32, alpha: f32) {
        if self.time < self.title_delay {
            return;
        }
        let letters: Vec<char> = TITLE.chars().collect();
        // Shrink the title to fit narrow areas.
        let size = 46.0f32.min((width - 60.0).max(80.0) / (0.72 * letters.len() as f32));
        let advance = size * 0.72;
        let total = advance * letters.len() as f32;
        let centre = origin + vec2(width / 2.0, height / 2.0);
        let left = centre.x - total / 2.0;

        // Dark band so the title reads over the rain.
        let band = ((self.time - self.title_delay) / 1.0).clamp(0.0, 1.0) * 0.75 * alpha;
        let band_rect = egui::Rect::from_center_size(centre, vec2(total + size * 1.3, size * 1.65));
        painter.rect_filled(band_rect, 6.0, Color32::BLACK.gamma_multiply(band));

        let title_font = FontId::monospace(size);
        let noise_font = FontId::new(size, self.font.family.clone());
        for (i, &letter) in letters.iter().enumerate() {
            if letter == ' ' {
                continue;
            }
            let pos = pos2(left + advance * (i as f32 + 0.5), centre.y);
            if self.time < self.title_lock[i] {
                let colour = Color32::from_rgb(40, 220, 90).gamma_multiply(0.8 * alpha);
                painter.text(pos, egui::Align2::CENTER_CENTER, self.title_noise[i], noise_font.clone(), colour);
                continue;
            }
            // Locked: a brief white flash settling to bright green, with a soft glow.
            let since = self.time - self.title_lock[i];
            let flash = (1.0 - since / 0.4).clamp(0.0, 1.0);
            let pulse = 0.85 + 0.15 * (self.time * 2.2 + i as f32 * 0.6).sin();
            let glow = Color32::from_rgb(0, 255, 70).gamma_multiply(0.35 * alpha * pulse);
            let g_off = (size / 23.0).max(1.0);
            for offset in [vec2(-g_off, 0.0), vec2(g_off, 0.0), vec2(0.0, -g_off), vec2(0.0, g_off)] {
                painter.text(pos + offset, egui::Align2::CENTER_CENTER, letter, title_font.clone(), glow);
            }
            let g = 255;
            let rb = (120.0 + 135.0 * flash) as u8;
            let colour = Color32::from_rgb(rb, g, rb).gamma_multiply(alpha);
            painter.text(pos, egui::Align2::CENTER_CENTER, letter, title_font.clone(), colour);
        }
    }
}
