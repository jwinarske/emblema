//! A resize sweep: the window resizes itself through a set of sizes, draws a
//! few frames at each, and reports what presenting cost.
//!
//! `EMBLEMA_PLAYGROUND_SWEEP=1 cargo run` runs it and quits. It is here
//! because the question it answers -- does a real window's swapchain get
//! rebuilt when nothing asked it to be, and does it follow the window -- is
//! one a person dragging a corner answers badly: a sweep is the same each
//! time, on each machine, and says it in numbers (#446).

use emblema::{Extent2D, PixelFormat};
use std::path::{Path, PathBuf};
use winit::dpi::LogicalSize;

/// Frames drawn at each size before moving on. Enough that a swapchain the
/// presentation engine keeps calling stale shows a count that grows with them.
pub const FRAMES_PER_SIZE: u32 = 30;

/// Sizes in logical points, chosen to vary both axes and both aspects: wide,
/// tall, large, an odd size no scale factor divides evenly, and back to where
/// it started.
const SIZES: [(f64, f64); 7] = [
    (1024.0, 640.0),
    (400.0, 900.0),
    (1600.0, 1000.0),
    (333.0, 217.0),
    (1280.0, 720.0),
    (900.0, 400.0),
    (768.0, 768.0),
];

/// How many sizes a sweep visits.
pub const SIZE_COUNT: usize = SIZES.len();

pub struct Sweep {
    next: usize,
    frames: u32,
    /// Resizes winit reported, and so reconfigures the playground asked for.
    pub reconfigures: u64,
    rows: Vec<String>,
    pub done: bool,
    /// Where to write the last frame at each size, when
    /// `EMBLEMA_PLAYGROUND_CAPTURE` names a directory.
    capture: Option<PathBuf>,
}

/// What the swapchain said after the frames at one size.
pub struct Reading {
    pub window: Extent2D,
    pub swapchain: Extent2D,
    pub presented: u64,
    pub stale_rebuilds: u64,
    pub throttle_waits: u64,
}

impl Sweep {
    /// A sweep, if the environment asks for one.
    pub fn from_env() -> Option<Self> {
        std::env::var_os("EMBLEMA_PLAYGROUND_SWEEP").map(|_| Self {
            next: 0,
            frames: 0,
            reconfigures: 0,
            rows: Vec::new(),
            done: false,
            capture: std::env::var_os("EMBLEMA_PLAYGROUND_CAPTURE").map(PathBuf::from),
        })
    }

    /// The first size to ask the window for.
    pub fn first(&mut self) -> LogicalSize<f64> {
        self.next = 1;
        let (w, h) = SIZES[0];
        LogicalSize::new(w, h)
    }

    /// One frame presented. Returns the next size to ask for once this one
    /// has had its frames, after recording what it cost.
    pub fn frame(&mut self, reading: impl FnOnce() -> Reading) -> Option<LogicalSize<f64>> {
        self.frames += 1;
        if self.frames < FRAMES_PER_SIZE {
            return None;
        }
        self.frames = 0;
        let r = reading();
        let (w, h) = SIZES[self.next - 1];
        self.rows.push(format!(
            "{:>11} {:>11} {:>11} {:>9} {:>14} {:>13} {:>14}",
            format!("{w}x{h}"),
            format!("{}x{}", r.window.width, r.window.height),
            format!("{}x{}", r.swapchain.width, r.swapchain.height),
            r.presented,
            r.stale_rebuilds,
            r.throttle_waits,
            self.reconfigures,
        ));
        if self.next == SIZES.len() {
            self.done = true;
            return None;
        }
        let (w, h) = SIZES[self.next];
        self.next += 1;
        Some(LogicalSize::new(w, h))
    }

    /// Where to write the frame about to be drawn, if it is the last at its
    /// size and captures are wanted. Named by the window's size in pixels.
    pub fn capture_path(&self, width: u32, height: u32) -> Option<PathBuf> {
        let dir = self.capture.as_ref()?;
        (self.frames + 1 == FRAMES_PER_SIZE)
            .then(|| dir.join(format!("sweep-{}-{width}x{height}.ppm", self.next)))
    }

    /// The table, running totals per row, for the log.
    pub fn report(&self) -> String {
        let mut out = format!(
            "{:>11} {:>11} {:>11} {:>9} {:>14} {:>13} {:>14}\n",
            "asked",
            "window",
            "swapchain",
            "presented",
            "stale rebuilds",
            "throttle",
            "reconfigures"
        );
        for row in &self.rows {
            out.push_str(row);
            out.push('\n');
        }
        out
    }
}

/// Write an 8-bit RGBA or BGRA frame as a binary PPM, dropping alpha.
///
/// PPM because every viewer reads it and it needs no encoder, as the gallery
/// writes its sheet (`cargo xtask gallery`).
pub fn write_ppm(
    path: &Path,
    extent: Extent2D,
    format: PixelFormat,
    bytes: &[u8],
) -> std::io::Result<()> {
    let (r, b) = match format {
        PixelFormat::Bgra8Unorm => (2, 0),
        PixelFormat::Rgba8Unorm => (0, 2),
        other => {
            return Err(std::io::Error::other(format!(
                "a {other:?} frame, which this does not write"
            )))
        }
    };
    let pixels = (extent.width * extent.height) as usize;
    if bytes.len() < pixels * 4 {
        return Err(std::io::Error::other("fewer bytes than the extent needs"));
    }
    let mut out = format!("P6\n{} {}\n255\n", extent.width, extent.height).into_bytes();
    out.reserve(pixels * 3);
    for px in bytes[..pixels * 4].chunks_exact(4) {
        out.extend_from_slice(&[px[r], px[1], px[b]]);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, out)
}
