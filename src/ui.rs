use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const DEFAULT_TERMINAL_WIDTH: usize = 80;
const SHIP_WIDTH: usize = 17;
const FRAME_INTERVAL: Duration = Duration::from_millis(50);
const FINISH_HOLD: Duration = Duration::from_millis(150);
const LINE_COUNT: usize = 7;

const SHIP_SMOKE_FRAMES: [&str; 3] = [
    ".o O             ",
    "oO .             ",
    "O. o             ",
];
const SHIP_TOP: &str = "   _||_          ";
const SHIP_MID: &str = "___/_|__\x1b[91m⣏⣉⣹\x1b[0m_\x1b[96m⣏⣉⣹\x1b[0m__";
const SHIP_HULL: &str = "\\_______________/";
const WATER_BLUE: &str = "\x1b[94m";
const ANSI_RESET: &str = "\x1b[0m";

struct ProgressState {
    transferred_bytes: AtomicU64,
    percent: AtomicU8,
    running: AtomicBool,
    finished: AtomicBool,
}

/// Animated terminal loading screen showing an ASCII cargo ship with transfer progress.
pub struct LoadingScreen {
    state: Arc<ProgressState>,
    handle: Option<JoinHandle<()>>,
    is_tty: bool,
}

impl LoadingScreen {
    /// Starts the loading animation on stderr if stderr is a terminal.
    pub fn start(label: &str) -> Self {
        let is_tty = io::stderr().is_terminal();
        let state = Arc::new(ProgressState {
            transferred_bytes: AtomicU64::new(0),
            percent: AtomicU8::new(0),
            running: AtomicBool::new(is_tty),
            finished: AtomicBool::new(false),
        });

        if !is_tty {
            return Self {
                state,
                handle: None,
                is_tty: false,
            };
        }

        let state_bg = Arc::clone(&state);
        let label = label.to_string();
        let total_width = terminal_width().saturating_sub(4).max(SHIP_WIDTH + 10);
        let handle = thread::spawn(move || {
            let mut err = io::stderr();
            let _ = write!(err, "\x1b[?25l");
            let _ = err.flush();

            let mut drawn = false;
            let mut frame = 0usize;
            while state_bg.running.load(Ordering::Relaxed) {
                let bytes = state_bg.transferred_bytes.load(Ordering::Relaxed);
                let pct = state_bg.percent.load(Ordering::Relaxed);
                draw_frame(&mut err, &mut drawn, &label, bytes, pct, total_width, frame);
                frame = frame.wrapping_add(1);
                thread::sleep(FRAME_INTERVAL);
            }

            if drawn && state_bg.finished.load(Ordering::Relaxed) {
                let bytes = state_bg.transferred_bytes.load(Ordering::Relaxed);
                draw_frame(&mut err, &mut drawn, &label, bytes, 100, total_width, frame);
                thread::sleep(FINISH_HOLD);
            }

            if drawn {
                let _ = write!(err, "\x1b[{LINE_COUNT}A\r\x1b[J");
            }
            let _ = write!(err, "\x1b[?25h");
            let _ = err.flush();
        });

        Self {
            state,
            handle: Some(handle),
            is_tty: true,
        }
    }

    /// Updates the displayed transferred bytes and completion percentage (0..=100).
    pub fn update(&self, transferred_bytes: u64, percent: u8) {
        self.state
            .transferred_bytes
            .store(transferred_bytes, Ordering::Relaxed);
        self.state
            .percent
            .store(percent.min(100), Ordering::Relaxed);
    }

    /// Marks the transfer as finished so the ship reaches the other side before clearing.
    pub fn finish(mut self) {
        self.state.percent.store(100, Ordering::Relaxed);
        self.state.finished.store(true, Ordering::Relaxed);
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        if !self.is_tty {
            return;
        }
        self.state.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LoadingScreen {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn terminal_width() -> usize {
    if let Ok(tty) = File::open("/dev/tty") {
        if let Ok(out) = Command::new("stty")
            .arg("size")
            .stdin(Stdio::from(tty))
            .output()
        {
            if out.status.success() {
                if let Some(cols) = String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    if cols > 0 {
                        return cols;
                    }
                }
            }
        }
    }

    std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(DEFAULT_TERMINAL_WIDTH)
}

fn draw_frame(
    err: &mut impl Write,
    drawn: &mut bool,
    label: &str,
    bytes: u64,
    percent: u8,
    total_width: usize,
    frame: usize,
) {
    if *drawn {
        let _ = write!(err, "\x1b[{LINE_COUNT}A");
    }
    let lines = render_frame(bytes, percent, label, total_width, frame);
    for line in &lines {
        let _ = writeln!(err, "\r\x1b[2K{line}");
    }
    let _ = err.flush();
    *drawn = true;
}

fn render_frame(
    transferred_bytes: u64,
    percent: u8,
    label: &str,
    total_width: usize,
    frame: usize,
) -> [String; LINE_COUNT] {
    let total_width = total_width.max(SHIP_WIDTH + 10);
    let track_steps = total_width - SHIP_WIDTH;
    let pct = percent.min(100);
    let pos = (track_steps * (pct as usize)) / 100;
    let pad = " ".repeat(pos);

    let left = "[remote]";
    let right = "[client]";
    let gap = " ".repeat(total_width.saturating_sub(left.len() + right.len()));
    let header = format!("  {left}{gap}{right}");

    let smoke_art = SHIP_SMOKE_FRAMES[(frame / 4) % SHIP_SMOKE_FRAMES.len()];
    let ship_smoke = format!("  {pad}{smoke_art}");
    let ship_top = format!("  {pad}{SHIP_TOP}");
    let ship_mid = format!("  {pad}{SHIP_MID}");
    let ship_hull = format!("  {pad}{SHIP_HULL}");
    let sea = format!("  {WATER_BLUE}{}{ANSI_RESET}", "~".repeat(total_width));

    let size = format_bytes(transferred_bytes);
    let status = format!("  {label}  {size} ({pct}%)");

    [
        header, ship_smoke, ship_top, ship_mid, ship_hull, sea, status,
    ]
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else if (bytes as f64) < GB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else {
        format!("{:.2} GB", bytes as f64 / GB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_ascii_cargo_ship_advancing_with_progress() {
        let total_width = 64;
        let track_steps = total_width - SHIP_WIDTH;

        let f0 = render_frame(0, 0, "Shipping binary to client", total_width, 0);
        let f50 = render_frame(512 * 1024, 50, "Shipping binary to client", total_width, 4);
        let f100 = render_frame(
            1024 * 1024,
            100,
            "Shipping binary to client",
            total_width,
            8,
        );

        assert_eq!(f0[1], format!("  {}", SHIP_SMOKE_FRAMES[0]));
        assert_eq!(f0[2], format!("  {SHIP_TOP}"));
        assert_eq!(f0[3], format!("  {SHIP_MID}"));
        assert_eq!(f0[4], format!("  {SHIP_HULL}"));
        assert_eq!(
            f0[5],
            format!("  {WATER_BLUE}{}{ANSI_RESET}", "~".repeat(total_width))
        );
        assert!(f0[6].contains("0 B (0%)"));

        let half_pad = " ".repeat(track_steps / 2);
        assert_eq!(f50[1], format!("  {half_pad}{}", SHIP_SMOKE_FRAMES[1]));
        assert_eq!(f50[3], format!("  {half_pad}{SHIP_MID}"));
        assert!(f50[6].contains("512.0 KB (50%)"));

        let full_pad = " ".repeat(track_steps);
        assert_eq!(f100[3], format!("  {full_pad}{SHIP_MID}"));
        assert!(f100[6].contains("1.00 MB (100%)"));
    }

    #[test]
    fn clamps_percentage_above_100() {
        let total_width = 64;
        let track_steps = total_width - SHIP_WIDTH;
        let clamped = render_frame(2048, 150, "Shipping", total_width, 0);
        let full_pad = " ".repeat(track_steps);
        assert_eq!(clamped[3], format!("  {full_pad}{SHIP_MID}"));
        assert!(clamped[6].contains("2.0 KB (100%)"));
    }

    #[test]
    fn loading_screen_start_update_finish_and_drop_is_safe() {
        let screen = LoadingScreen::start("Shipping binary to client");
        screen.update(1024, 50);
        screen.finish();

        let _dropped = LoadingScreen::start("Shipping binary to client");
    }
}
