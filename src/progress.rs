//! Shared transfer progress reporting for XMODEM, YMODEM and ZMODEM.

use std::io::Write;
use std::time::{Duration, Instant};
use std::path::Path;

use crate::serial::StatusWriter;

/// Direction of a file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Send,
    Receive,
}

impl TransferDirection {
    fn title(self) -> &'static str {
        match self {
            Self::Send => "Sending",
            Self::Receive => "Receiving",
        }
    }

    fn past_tense(self) -> &'static str {
        match self {
            Self::Send => "sent",
            Self::Receive => "received",
        }
    }
}

/// True when stderr is the same terminal the protocol runs over: the usual
/// `sz`/`rz` inside a terminal emulator, where stdout and stderr are one
/// pty. Anything written to stderr then lands in the ZModem/XModem stream
/// and corrupts it (a strict terminal cancels on the first bad packet, C
/// lrz falls back to ZRPOS). C lsz only draws its progress line at -vv for
/// the same reason. Over a separate line (`sz -v < /dev/ttyS0 > /dev/ttyS0`)
/// or with stderr redirected, live progress is safe.
fn stderr_shares_line() -> bool {
    use nix::sys::stat::{fstat, SFlag};
    let tty_dev = |fd| {
        fstat(fd).ok().filter(|st| {
            SFlag::from_bits_truncate(st.st_mode) & SFlag::S_IFMT == SFlag::S_IFCHR
        }).map(|st| st.st_rdev)
    };
    matches!((tty_dev(1), tty_dev(2)), (Some(out), Some(err)) if out == err)
}

/// Reports transfer progress to stderr.
pub struct Progress {
    started: Instant,
    last_update: Instant,
    displayed: u64,
    /// Offset the transfer started at (ZModem resume): not counted in B/s.
    start: u64,
    direction: TransferDirection,
    total: Option<u64>,
    /// -v given, not -q, and stderr is not the protocol line itself.
    visible: bool,
    status: StatusWriter,
    finished: bool,
}

impl Progress {
    pub fn new(
        path: &Path,
        direction: TransferDirection,
        total: Option<u64>,
        start: u64,
        quiet: bool,
        verbosity: u8,
    ) -> Self {
        let mut status = StatusWriter::new();
        let visible = !quiet && verbosity > 0 && !stderr_shares_line();
        if visible {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
            let _ = write!(status, "\r{}: {}\r\n", direction.title(), name);
        }
        let now = Instant::now();
        Self {
            started: now,
            last_update: now - Duration::from_millis(100),
            displayed: start,
            start,
            direction,
            total,
            visible,
            status,
            finished: false,
        }
    }

    pub fn update(&mut self, position: u64, force: bool) {
        if !self.visible {
            return;
        }

        let now = Instant::now();
        if !force && now.duration_since(self.last_update) < Duration::from_millis(100) {
            return;
        }

        self.displayed = position;

        let elapsed_ms = now.duration_since(self.started).as_millis() as u64;
        let bps = (self.displayed.saturating_sub(self.start) * 1000)
            .checked_div(elapsed_ms)
            .unwrap_or(0);
        let label = self.direction.past_tense();

        match self.total {
            Some(total) => {
                let displayed = self.displayed.min(total);
                let _ = write!(
                    self.status,
                    "\rBytes {}: {}/{} ({}%)  \x1b[K",
                    label, displayed, total,
                    (displayed * 100).checked_div(total).unwrap_or(100)
                );
            }
            None => {
                let _ = write!(
                    self.status,
                    "\rBytes {}: {}   \x1b[K",
                    label, self.displayed
                );
            }
        }
        if elapsed_ms >= 1000 {
            let _ = write!(self.status, "B/s: {}", bps);
        }
        self.last_update = now;
    }

    pub fn finish(&mut self, position: u64) {
        if self.visible {
            self.update(position, true);
            let _ = write!(self.status, "\r\n");
        }
        self.finished = true;
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.visible && !self.finished {
            let _ = write!(self.status, "\r\n");
        }
    }
}
