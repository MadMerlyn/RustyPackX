//! The credits "cracktro": starfield, spinning cube, spectrum line and sine scroller,
//! with the Comic Bakery remix playing (rodio) and analysed by FFT (rustfft).

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontId, Pos2, Stroke, pos2, vec2};
use rodio::Source;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

const MUSIC: &[u8] = include_bytes!("../assets/Stuart Wilson - Not Another Comic Bakery Remix.mp3");
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 400.0;
const TICK: Duration = Duration::from_millis(64);
const FFT_SIZE: usize = 1024;

const MESSAGE: &str = "RustyPackX brought to you by Team Resurgent and in collaboration with Team Cerbios, what application wouldn't be complete without some retro style credits... RustyPackX is a Rust reimplementation of Repackinator, which is Open Source on our GitHub and is open to the Community to contribute to and help evolve the application into something amazing... Music is a remix of the C64 classic Comic Bakery by Stuart Wilson... Coding by EqUiNoX... Application Design by EqUiNoX, HoRnEyDvL, Hazeno... Testing by HoRnEyDvL, Hazeno, Rocky5, navi, Zatchbot... Shout outs in no particular order go to Grizzly Adams, Kekule, Blackbolt, Ryzee119, Xbox7887, Incursion64, Redline99, Empreal96, Fredr1kh, Braxton, Natetronn... Keep your eye out for more future applications from Team Resurgent... Til then, enjoy, and we will see you on our discord................................................................................. ";

/// A tiny xorshift RNG; the effect does not need anything better.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, lo: i32, hi: i32) -> f32 {
        (lo + (self.next() % (hi - lo) as u64) as i32) as f32
    }

    fn unit(&mut self) -> f32 {
        (self.next() % 1_000_000) as f32 / 1_000_000.0
    }
}

struct Star {
    pos: egui::Vec2,
    scale: f32,
}

/// Row-vector 4x4 matrices (System.Numerics conventions).
type Mat4 = [[f32; 4]; 4];

fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut r = [[0.0; 4]; 4];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}

fn rotation(axis: usize, angle: f32) -> Mat4 {
    let (s, c) = angle.sin_cos();
    match axis {
        0 => [[1.0, 0.0, 0.0, 0.0], [0.0, c, s, 0.0], [0.0, -s, c, 0.0], [0.0, 0.0, 0.0, 1.0]],
        1 => [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [0.0, 0.0, 0.0, 1.0]],
        _ => [[c, s, 0.0, 0.0], [-s, c, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
    }
}

fn look_at(eye: [f32; 3]) -> Mat4 {
    // Target is the origin, up is +Y.
    let norm = |v: [f32; 3]| {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        [v[0] / l, v[1] / l, v[2] / l]
    };
    let cross =
        |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let z = norm(eye);
    let x = norm(cross([0.0, 1.0, 0.0], z));
    let y = cross(z, x);
    [
        [x[0], y[0], z[0], 0.0],
        [x[1], y[1], z[1], 0.0],
        [x[2], y[2], z[2], 0.0],
        [-dot(x, eye), -dot(y, eye), -dot(z, eye), 1.0],
    ]
}

fn perspective(fov: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let y = 1.0 / (fov / 2.0).tan();
    let x = y / aspect;
    [
        [x, 0.0, 0.0, 0.0],
        [0.0, y, 0.0, 0.0],
        [0.0, 0.0, far / (near - far), -1.0],
        [0.0, 0.0, near * far / (near - far), 0.0],
    ]
}

fn project(v: [f32; 3], m: &Mat4) -> Pos2 {
    let t = |j: usize| v[0] * m[0][j] + v[1] * m[1][j] + v[2] * m[2][j] + m[3][j];
    let w = t(3);
    pos2((1.0 + t(0) / w) * WIDTH / 2.0, (1.0 - t(1) / w) * HEIGHT / 2.0)
}

/// Passes audio through while keeping the most recent mono samples for the analyser.
struct Tap<S> {
    inner: S,
    history: Arc<Mutex<VecDeque<f32>>>,
    channel: u16,
    mix: f32,
}

impl<S: Source> Iterator for Tap<S> {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        let channels = self.inner.channels().get();
        self.mix += sample;
        self.channel += 1;
        if self.channel >= channels {
            if let Ok(mut history) = self.history.lock() {
                if history.len() >= FFT_SIZE * 4 {
                    history.pop_front();
                }
                history.push_back(self.mix / channels as f32);
            }
            self.mix = 0.0;
            self.channel = 0;
        }
        Some(sample)
    }
}

impl<S: Source> Source for Tap<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

struct Audio {
    _sink: rodio::MixerDeviceSink,
    _player: rodio::Player,
    history: Arc<Mutex<VecDeque<f32>>>,
}

impl Audio {
    fn start() -> Option<Self> {
        let mut sink = rodio::DeviceSinkBuilder::open_default_sink().ok()?;
        sink.log_on_drop(false);
        let decoder = rodio::Decoder::new_looped(Cursor::new(MUSIC)).ok()?;
        let history = Arc::new(Mutex::new(VecDeque::with_capacity(FFT_SIZE * 4)));
        let player = rodio::Player::connect_new(sink.mixer());
        player.append(Tap { inner: decoder, history: history.clone(), channel: 0, mix: 0.0 });
        player.play();
        Some(Self { _sink: sink, _player: player, history })
    }

    /// Hann-windowed magnitude spectrum of the latest samples, scaled to 0..=200.
    fn spectrum(&self) -> Option<Vec<f32>> {
        let samples: Vec<f32> = {
            let history = self.history.lock().ok()?;
            if history.len() < FFT_SIZE {
                return None;
            }
            history.iter().skip(history.len() - FFT_SIZE).copied().collect()
        };
        let mut buffer: Vec<Complex<f32>> = samples
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let w = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (FFT_SIZE - 1) as f32).cos();
                Complex::new(s * w, 0.0)
            })
            .collect();
        FftPlanner::new().plan_fft_forward(FFT_SIZE).process(&mut buffer);
        Some(
            buffer[..FFT_SIZE / 2]
                .iter()
                .map(|c| {
                    let magnitude = c.norm() / (FFT_SIZE as f32 / 4.0);
                    let db = 20.0 * magnitude.max(1e-6).log10();
                    ((db + 60.0) / 60.0).clamp(0.0, 1.0) * 200.0
                })
                .collect(),
        )
    }
}

pub struct Cracktro {
    stars: Vec<Star>,
    rng: Rng,
    char_offset: usize,
    scroll_pos: f32,
    cube_angle: f32,
    stars_angle: f32,
    scroller_angle: f32,
    world: Mat4,
    view_proj: Mat4,
    last_tick: Instant,
    audio: Option<Audio>,
    message: Vec<char>,
}

const CUBE: [[f32; 3]; 8] = [
    [-2.0, -2.0, -2.0],
    [2.0, -2.0, -2.0],
    [2.0, 2.0, -2.0],
    [-2.0, 2.0, -2.0],
    [-2.0, -2.0, 2.0],
    [2.0, -2.0, 2.0],
    [2.0, 2.0, 2.0],
    [-2.0, 2.0, 2.0],
];
const EDGES: [(usize, usize); 12] =
    [(0, 1), (1, 2), (2, 3), (3, 0), (4, 5), (5, 6), (6, 7), (7, 4), (0, 4), (1, 5), (2, 6), (3, 7)];

impl Cracktro {
    pub fn new() -> Self {
        let seed = Instant::now().elapsed().as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15;
        let mut rng = Rng(seed | 1);
        let stars = (0..50)
            .map(|_| Star { pos: vec2(rng.range(-300, 300), rng.range(-200, 200)), scale: rng.unit() * 2.0 })
            .collect();
        let view_proj = mul(&look_at([-8.0, 0.0, 0.0]), &perspective(60f32.to_radians(), WIDTH / HEIGHT, 1.0, 10.0));
        Self {
            stars,
            rng,
            char_offset: 0,
            scroll_pos: 0.0,
            cube_angle: 0.0,
            stars_angle: 0.0,
            scroller_angle: 0.0,
            world: rotation(0, 0.0),
            view_proj,
            last_tick: Instant::now(),
            audio: Audio::start(),
            message: MESSAGE.chars().collect(),
        }
    }

    /// Advances the animation by one 64 ms step.
    fn tick(&mut self) {
        let wrap = |a: &mut f32, step: f32| {
            *a += step;
            if *a >= 360.0 {
                *a -= 360.0;
            }
        };
        wrap(&mut self.stars_angle, 2.0);
        wrap(&mut self.cube_angle, 1.0);
        wrap(&mut self.scroller_angle, 2.0);

        for star in &mut self.stars {
            star.scale += 0.01;
            if star.scale >= 2.0 {
                star.pos = vec2(self.rng.range(-300, 300), self.rng.range(-200, 200));
                star.scale = 0.01;
            }
        }
        let a = self.cube_angle.to_radians();
        self.world = mul(&mul(&rotation(0, a), &rotation(1, a)), &rotation(2, a));

        self.scroll_pos += 4.0;
        if self.scroll_pos > 40.0 {
            self.scroll_pos -= 40.0;
            self.char_offset = (self.char_offset + 1) % self.message.len();
        }
    }

    fn paint(&self, painter: &egui::Painter, origin: Pos2) {
        let at = |p: Pos2| origin + p.to_vec2();
        painter.rect_filled(egui::Rect::from_min_size(origin, vec2(WIDTH, HEIGHT)), 0.0, Color32::BLACK);

        // Starfield
        let (sin, cos) = self.stars_angle.to_radians().sin_cos();
        let centre = vec2(300.0 + sin * 50.0, 200.0 + cos * 50.0);
        for star in &self.stars {
            let p = Pos2::ZERO + star.pos * star.scale + centre;
            painter.line_segment([at(p), at(p + vec2(1.0, 1.0))], Stroke::new(1.0, Color32::YELLOW));
        }

        // Cube
        let m = mul(&self.world, &self.view_proj);
        for (a, b) in EDGES {
            let (p1, p2) = (at(project(CUBE[a], &m)), at(project(CUBE[b], &m)));
            painter.circle(p1, 3.0, Color32::from_rgb(255, 0, 255), Stroke::new(1.0, Color32::from_rgb(255, 0, 255)));
            painter.line_segment([p1, p2], Stroke::new(1.0, Color32::BLUE));
        }

        // Spectrum
        if let Some(spectrum) = self.audio.as_ref().and_then(Audio::spectrum) {
            let n = spectrum.len() as f32;
            let mut points = vec![at(pos2(0.0, 390.0))];
            points.extend(
                spectrum
                    .iter()
                    .enumerate()
                    .step_by(8)
                    .map(|(i, v)| at(pos2((i as f32 + 1.0) * (WIDTH / (n + 1.0)), 390.0 - v))),
            );
            points.push(at(pos2(WIDTH, 390.0)));
            painter.add(egui::Shape::line(points, Stroke::new(1.0, Color32::RED)));
        }

        // Sine scroller
        let font = FontId::proportional(40.0);
        let (mut x, mut y, mut i) = (0.0f32, 0.0f32, self.char_offset);
        while x < WIDTH + 40.0 {
            let peak = (self.scroller_angle + y).to_radians().sin();
            let pos = pos2(x - self.scroll_pos - 10.0, 200.0 + peak * 100.0);
            painter.text(at(pos), egui::Align2::LEFT_TOP, self.message[i], font.clone(), Color32::WHITE);
            i = (i + 1) % self.message.len();
            x += 40.0;
            y += 2.0;
        }
    }

    /// Draws the credits dialog. Returns `false` once it is closed.
    pub fn ui(&mut self, ctx: &egui::Context) -> bool {
        while self.last_tick.elapsed() >= TICK {
            self.last_tick += TICK;
            self.tick();
        }
        ctx.request_repaint_after(Duration::from_millis(16));
        let mut open = true;
        let response = egui::Modal::new(egui::Id::unique("credits")).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Credits");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        open = false;
                    }
                });
            });
            let (rect, _) = ui.allocate_exact_size(vec2(WIDTH, HEIGHT), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            self.paint(&painter, rect.min);
        });
        if response.should_close() {
            open = false;
        }
        open
    }
}
