use nix::{libc, sys::termios};
use rzsz::zmodem::frame::CANCEL;
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    low_level,
};
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

/// The peer has stopped once nothing arrived for this long. Must exceed the
/// round trip: our cancel has to get there, and what was sent before it here.
const QUIET: Duration = Duration::from_secs(1);
/// Stop waiting for a peer that keeps sending regardless.
const DRAIN_LIMIT: Duration = Duration::from_secs(60);

/// Long options of C lsz/lrz (0.12.20 and 0.13) that take a value.
const LONG_WITH_VALUE: [&str; 17] = [
    "bufsize", "cmdtries", "command", "command-tries", "debug", "delay-startup",
    "errors", "framelen", "immediate-command", "journal", "min-bps", "min-bps-time",
    "packetlen", "stop-at", "tcp-client", "timeout", "windowsize",
];

/// The command line without the options that take a value. We support none of
/// them, but the value must not pass for a file name: `sz --bufsize 4096 f`.
pub fn args(send: bool) -> Vec<String> {
    without_values(std::env::args(), send)
}

fn without_values(mut args: impl Iterator<Item = String>, send: bool) -> Vec<String> {
    // -c and -C are plain flags for lrz.
    let short = if send { "ABCJLMcilmstw" } else { "ABJMmstw" };
    let mut kept: Vec<String> = args.next().into_iter().collect();
    while let Some(arg) = args.next() {
        if arg == "--" {
            kept.push(arg);
            kept.extend(args);
            break;
        }
        if let Some(name) = arg.strip_prefix("--") {
            // --name=value is one argument, ignored like any unknown option.
            if LONG_WITH_VALUE.contains(&name) {
                args.next();
                continue;
            }
        } else if let Some(flags) = arg.strip_prefix('-') {
            if let Some(at) = flags.find(|c| short.contains(c)) {
                // -t60 or -t 60, and other flags may come first: -vt60
                if at + 1 == flags.len() {
                    args.next();
                }
                if at > 0 {
                    kept.push(arg[..=at].to_string());
                }
                continue;
            }
        }
        kept.push(arg);
    }
    kept
}

/// Announce a receiver the way C lrz does. The iTerm2 trigger everybody uses
/// wants the first ZRINIT on the same line: `rz waiting to receive.\*\*B0100`.
#[allow(dead_code)] // rsz only sends
pub fn greet_sender() {
    let mut out = io::stdout();
    let _ = out.write_all(b"rz waiting to receive.").and_then(|()| out.flush());
}

/// The terminal is back after a receive: take the greeting off its line and
/// print what had to wait.
#[allow(dead_code)] // rsz only sends
pub fn end_receive(notices: &[String]) {
    if io::stderr().is_terminal() {
        eprint!("\r\x1b[K");
    }
    for notice in notices {
        eprintln!("\r{notice}");
    }
}

// Each CLI owns stdin for one transfer. Install before entering raw mode,
// without changing signal dispositions for library users or pipe transfers.
pub fn restore_on_signal() -> io::Result<()> {
    let Ok(saved) = termios::tcgetattr(io::stdin()) else {
        return Ok(());
    };
    let original: libc::termios = saved.into();
    for signal in [SIGINT, SIGTERM] {
        // SAFETY: query the current disposition without modifying it. Respect
        // signals ignored by the parent (e.g. SIGINT for a background job).
        unsafe {
            let mut action = std::mem::zeroed::<libc::sigaction>();
            if libc::sigaction(signal, std::ptr::null(), &mut action) == -1 {
                return Err(io::Error::last_os_error());
            }
            if action.sa_sigaction == libc::SIG_IGN {
                continue;
            }

            // The handler owns a copy of the attributes and uses only
            // async-signal-safe operations. Never wait for stopped output.
            low_level::register(signal, move || {
                // In a background process group, touching the terminal would
                // stop us right here (SIGTTIN, SIGTTOU): `kill %1` would never
                // finish. The terminal belongs to the shell then, so leave it
                // alone. We can also lose it while draining, if the shell only
                // waits for a parent that was killed with us: make read fail
                // instead of stopping us.
                let mut job_control = std::mem::zeroed::<libc::sigset_t>();
                libc::sigemptyset(&mut job_control);
                libc::sigaddset(&mut job_control, libc::SIGTTIN);
                libc::sigaddset(&mut job_control, libc::SIGTTOU);
                libc::sigprocmask(libc::SIG_BLOCK, &job_control, std::ptr::null_mut());

                stop_peer();
                if owns_terminal() {
                    libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original);
                }
                let _ = low_level::emulate_default_handler(signal);
            })?;
        }
    }
    Ok(())
}

/// For a failed receive, before the terminal goes back to the shell: a sender
/// that has not noticed would type the rest of the file into it.
#[allow(dead_code)] // rsz only sends
pub fn stop_sender<W: Write>(out: &mut W) {
    let _ = out.flush();
    if termios::tcgetattr(io::stdin()).is_ok() {
        // SAFETY: plain poll/read/write on stdin and stdout.
        unsafe { stop_peer() }
    } else {
        let _ = out.write_all(&CANCEL).and_then(|()| out.flush());
    }
}

/// -1: stdin is not our controlling terminal, so there is no job control.
unsafe fn owns_terminal() -> bool {
    let foreground = libc::tcgetpgrp(libc::STDIN_FILENO);
    foreground == -1 || foreground == libc::getpgrp()
}

/// Cancel the transfer and swallow what the peer sent before it noticed.
/// Otherwise the shell gets the rest of the file as keystrokes and runs it.
/// (C lrz sends the cancel too, but its TCIOFLUSH then drops it on a pty.)
///
/// Async-signal-safe: poll, read, write and the clock only.
unsafe fn stop_peer() {
    if !owns_terminal() {
        return;
    }
    let mut cancel = &CANCEL[..];
    let mut buf = [0u8; 4096];
    let start = Instant::now();
    let mut last_activity = start;
    loop {
        let now = Instant::now();
        let quiet = now - last_activity;
        if quiet >= QUIET || now - start >= DRAIN_LIMIT {
            return;
        }
        let mut fds = [
            libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: libc::STDOUT_FILENO, events: libc::POLLOUT, revents: 0 },
        ];
        // Output can be stopped or full: keep draining until it takes more.
        let count = if cancel.is_empty() { 1 } else { 2 };
        let timeout = (QUIET - quiet).as_millis() as libc::c_int + 1;
        if libc::poll(fds.as_mut_ptr(), count, timeout) < 0 {
            return;
        }
        if fds[1].revents != 0 {
            // One byte at a time: a longer write could block.
            if libc::write(libc::STDOUT_FILENO, cancel.as_ptr().cast(), 1) == 1 {
                cancel = &cancel[1..];
                last_activity = Instant::now();
            } else {
                cancel = &[];
            }
        }
        if fds[0].revents != 0 {
            if libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) <= 0 {
                return; // hung up, or no longer our terminal
            }
            last_activity = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(line: &str, send: bool) -> String {
        without_values(line.split(' ').map(String::from), send).join(" ")
    }

    #[test]
    fn values_are_not_files() {
        for (line, want) in [
            ("sz f --escape --binary --bufsize 4096", "sz f --escape --binary"),
            ("sz --bufsize=4096 f", "sz --bufsize=4096 f"),
            ("sz -t 60 f", "sz f"),
            ("sz -t60 f", "sz f"),
            ("sz -vt 60 -e f", "sz -v -e f"),
            ("sz -B8192 f", "sz f"),
            ("sz -c ls f", "sz f"),
            ("sz -v -- -t 60", "sz -v -- -t 60"),
            ("sz f -t", "sz f"),
            ("sz -8k f", "sz -8k f"),
        ] {
            assert_eq!(kept(line, true), want, "{line}");
        }
    }

    #[test]
    fn receiver_flags_without_value() {
        assert_eq!(kept("rz -c -C -O -p", false), "rz -c -C -O -p");
        assert_eq!(kept("rx -w 1024 f", false), "rx f");
    }
}
