//! zz — unified send/receive files with X/Y/ZModem protocol.
//!
//! Combines rsz (send) and rrz (receive) into one binary:
//!   zz file1 file2   →  send (equivalent to sz)
//!   zz               →  receive (equivalent to rz)
//!   rz  (symlink)    →  force receive mode
//!   sz  (symlink)    →  force send mode
//!
//! Part of the rzsz package, a Rust rewrite of lrzsz.

mod common;

use std::env;
use std::io::{stdin, stdout};
use std::path::{Path, PathBuf};
use std::process;

use rzsz::serial::reader::ModemReader;
use rzsz::serial::terminal::TerminalGuard;
use rzsz::zmodem::session::Session;
use rzsz::sender::{self, SenderConfig};
use rzsz::receiver::{self, ReceiverConfig};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Copy, Clone, PartialEq)]
enum Proto { Z, Y, X }

/// Detect (send/receive, protocol) from argv[0]. None → auto-detect (zz).
fn detect_mode(name: &str) -> Option<(bool, Proto)> {
    match name {
        "sz" | "rsz" | "lsz" => Some((true, Proto::Z)),
        "rz" | "rrz" | "lrz" => Some((false, Proto::Z)),
        "sb" | "rsb" | "lsb" => Some((true, Proto::Y)),
        "rb" | "rrb" | "lrb" => Some((false, Proto::Y)),
        "sx" | "rsx" | "lsx" => Some((true, Proto::X)),
        "rx" | "rrx" | "lrx" => Some((false, Proto::X)),
        _ => None,
    }
}

fn print_usage(name: &str) {
    eprintln!("Usage: {name} [options] [file...]");
    eprintln!("  With files: send files (ZModem)");
    eprintln!("  Without files: receive files (ZModem)\n");
    eprintln!("Send options:");
    eprintln!("  -f, --full-path     send full pathname");
    eprintln!("  -T, --turbo         turbo escape mode");
    eprintln!("  -k, --1024          use 1024 byte blocks");
    eprintln!("  -8, --try-8k        try 8K blocks\n");
    eprintln!("Receive options:");
    eprintln!("  -y, --overwrite     overwrite existing files");
    eprintln!("  -p, --protect       protect existing files (don't overwrite)");
    eprintln!("  -j, --junk-path     junk pathname (save to current dir only)");
    eprintln!("  -R, --restricted    restricted mode (default, no .. in paths)");
    eprintln!("  -U, --unrestrict    disable restricted mode\n");
    eprintln!("Common options:");
    eprintln!("  -v, --verbose       increase verbosity (repeatable)");
    eprintln!("  -q, --quiet         quiet mode");
    eprintln!("  -b, --binary        binary mode");
    eprintln!("  -a, --ascii         ASCII mode");
    eprintln!("  -e, --escape        escape all control characters");
    eprintln!("  -r, --resume        resume interrupted transfer");
    eprintln!("  -h, --help          show this help");
    eprintln!("      --version       show version");
}

fn main() {
    if let Err(e) = common::restore_on_signal() {
        eprintln!("cannot install signal handlers: {e}");
        process::exit(1);
    }
    let args: Vec<String> = env::args().collect();
    let program_name = args
        .first()
        .and_then(|a| a.rsplit('/').next())
        .unwrap_or("zz");

    let forced = detect_mode(program_name);

    // Parse options (shared between send and receive)
    let mut send_cfg = SenderConfig::default();
    let mut recv_cfg = ReceiverConfig {
        output_dir: PathBuf::from("."),
        ..Default::default()
    };
    let mut files: Vec<String> = Vec::new();
    let mut xmodem_1k = false;
    let mut i = 1;

    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            files.extend(args[i + 1..].iter().cloned());
            break;
        }
        match arg.as_str() {
            "-h" | "--help" => { print_usage(program_name); process::exit(0); }
            "--version" => { eprintln!("{program_name} {VERSION}"); process::exit(0); }
            // Common
            "-v" | "--verbose" => {
                send_cfg.verbosity = send_cfg.verbosity.saturating_add(1);
                recv_cfg.verbosity = recv_cfg.verbosity.saturating_add(1);
            }
            "-q" | "--quiet" => { send_cfg.quiet = true; recv_cfg.quiet = true; }
            "-b" | "--binary" => {
                send_cfg.binary = true; send_cfg.ascii = false;
                recv_cfg.binary = true; recv_cfg.ascii = false;
            }
            "-a" | "--ascii" => {
                send_cfg.ascii = true; send_cfg.binary = false;
                recv_cfg.ascii = true; recv_cfg.binary = false;
            }
            "-e" | "--escape" => { send_cfg.escape_ctrl = true; recv_cfg.escape_ctrl = true; }
            "-r" | "--resume" => { send_cfg.resume = true; recv_cfg.resume = true; }
            // Send-specific
            "-f" | "--full-path" => { send_cfg.full_path = true; }
            "-T" | "--turbo" => { send_cfg.turbo = true; }
            "-k" | "--1024" => { send_cfg.max_block = 1024; xmodem_1k = true; }
            "-8" | "--try-8k" => { send_cfg.max_block = 8192; xmodem_1k = true; }
            // Receive-specific
            "-y" | "--overwrite" => { recv_cfg.protect = false; recv_cfg.rename = false; }
            "-p" | "--protect" => { recv_cfg.protect = true; recv_cfg.rename = false; }
            "-j" | "--junk-path" => { recv_cfg.junk_path = true; }
            "-R" | "--restricted" => { recv_cfg.restricted = true; }
            "-U" | "--unrestrict" => { recv_cfg.restricted = false; }
            "-E" | "--rename" => { recv_cfg.rename = true; }
            // Combined short options
            other if other.starts_with('-') && !other.starts_with("--") && other.len() > 2 => {
                for ch in other[1..].chars() {
                    match ch {
                        'v' => { send_cfg.verbosity += 1; recv_cfg.verbosity += 1; }
                        'q' => { send_cfg.quiet = true; recv_cfg.quiet = true; }
                        'b' => { send_cfg.binary = true; recv_cfg.binary = true; }
                        'a' => { send_cfg.ascii = true; recv_cfg.ascii = true; }
                        'e' => { send_cfg.escape_ctrl = true; recv_cfg.escape_ctrl = true; }
                        'r' => { send_cfg.resume = true; recv_cfg.resume = true; }
                        'f' => send_cfg.full_path = true,
                        'T' => send_cfg.turbo = true,
                        'k' => { send_cfg.max_block = 1024; xmodem_1k = true; }
                        '8' => { send_cfg.max_block = 8192; xmodem_1k = true; }
                        'y' => { recv_cfg.protect = false; recv_cfg.rename = false; }
                        'p' => { recv_cfg.protect = true; recv_cfg.rename = false; }
                        'j' => recv_cfg.junk_path = true,
                        'R' => recv_cfg.restricted = true,
                        'U' => recv_cfg.restricted = false,
                        'E' => recv_cfg.rename = true,
                        'h' => { print_usage(program_name); process::exit(0); }
                        _ => {} // silently ignore for compat
                    }
                }
            }
            _ if arg.starts_with("--") => {} // ignore unknown long options
            _ if arg.starts_with('-') => {} // ignore unknown short options
            _ => { files.push(arg.clone()); }
        }
        i += 1;
    }

    // Determine mode: send or receive, and protocol
    let (is_send, proto) = match forced {
        Some((s, p)) => (s, p),
        None => (!files.is_empty(), Proto::Z), // zz: auto-detect, ZModem
    };

    match (is_send, proto) {
        (true, Proto::X) => {
            if files.is_empty() {
                eprintln!("usage: {program_name} [options] file");
                process::exit(1);
            }
            do_xmodem_send(program_name, &files[0], xmodem_1k, send_cfg.quiet, send_cfg.verbosity);
        }
        (false, Proto::X) => {
            let dest = files.first().cloned().unwrap_or_else(|| "xmodem.out".to_string());
            do_xmodem_receive(program_name, &dest, recv_cfg.quiet, recv_cfg.verbosity);
        }
        (true, Proto::Y) => {
            if files.is_empty() {
                eprintln!("usage: {program_name} [options] file...");
                process::exit(1);
            }
            do_ymodem_send(program_name, &files, send_cfg.quiet, send_cfg.verbosity);
        }
        (false, Proto::Y) => do_ymodem_receive(program_name, &recv_cfg),
        (true, Proto::Z) => {
            if files.is_empty() {
                eprintln!("usage: {program_name} [options] file...");
                process::exit(1);
            }
            do_send(program_name, &files, &send_cfg);
        }
        (false, Proto::Z) => do_receive(program_name, &recv_cfg),
    }
}

/// Ctrl+C before the peer answered almost always means the terminal has no
/// ZModem support (e.g. Windows Terminal): it just printed our handshake.
fn no_zmodem_hint(e: &rzsz::zmodem::session::ZError) -> &'static str {
    match e {
        rzsz::zmodem::session::ZError::Interrupted =>
            "\r\n(no ZModem reply from the terminal -- it may not support ZModem)",
        _ => "",
    }
}

fn exit_code_for(e: &rzsz::zmodem::session::ZError) -> i32 {
    match e {
        rzsz::zmodem::session::ZError::Interrupted => 130, // 128 + SIGINT
        _ => 1,
    }
}

/// Report an X/YModem failure and exit. Ctrl+C before the peer answered
/// (see `xmodem::is_user_abort`) gets a hint and exit code 130 like ZModem.
/// No cancel sequence: nothing on the other side is in X/YModem mode.
fn xy_fail(program_name: &str, e: &std::io::Error, proto: &str) -> ! {
    if rzsz::xmodem::is_user_abort(e) {
        eprintln!("\r{program_name}: {e}\r\n(no reply from the terminal -- it may not support {proto})");
        process::exit(130); // 128 + SIGINT
    }
    eprintln!("\r{program_name}: {e}");
    process::exit(1);
}

fn do_xmodem_send(program_name: &str, file: &str, use_1k: bool, quiet: bool, verbosity: u8) -> ! {
    let guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }
    let stdin_fd = stdin();
    let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
    let mut out = stdout().lock();
    let result = rzsz::xmodem::xmodem_send(&mut reader, &mut out, Path::new(file), use_1k, quiet, verbosity);
    drop(out); drop(reader); drop(guard);
    match result {
        Ok(bytes) => {
            if !quiet {
                if verbosity == 0 {
                    eprintln!("\rsent: {file}");
                }
                eprintln!("\rTotal 1 file(s): {bytes} bytes sent");
            }
            process::exit(0);
       }
        Err(e) => xy_fail(program_name, &e, "XModem"),
    }
}

fn do_xmodem_receive(program_name: &str, dest: &str, quiet: bool, verbosity: u8) -> ! {
    let guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }
    let stdin_fd = stdin();
    let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
    let mut out = stdout().lock();
    let result = rzsz::xmodem::xmodem_receive(&mut reader, &mut out, &PathBuf::from(dest), true, quiet, verbosity);
    if let Err(ref e) = result {
        if guard.is_some() && !rzsz::xmodem::is_user_abort(e) { common::stop_sender(&mut out); }
    }
    drop(out); drop(reader); drop(guard);
    match result {
        Ok(bytes) => {
            if !quiet {
                if verbosity == 0 {
                    eprintln!("\rreceived: {dest}");
                }
                eprintln!("\rTotal 1 file(s): {bytes} bytes received");
            }
            process::exit(0);
        }
        Err(e) => xy_fail(program_name, &e, "XModem"),
    }
}

fn do_ymodem_send(program_name: &str, files: &[String], quiet: bool, verbosity: u8) -> ! {
    let guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }
    let stdin_fd = stdin();
    let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
    let mut out = stdout().lock();
    let paths: Vec<&Path> = files.iter().map(|s| Path::new(s.as_str())).collect();
    let result = rzsz::ymodem::ymodem_send(&mut reader, &mut out, &paths, quiet, verbosity);
    drop(out); drop(reader); drop(guard);
    match result {
        Ok(bytes) => {
            if !quiet {
                if verbosity == 0 {
                    for path in &paths { eprintln!("\rsent: {}", path.display()); }
                }
                eprintln!("\rTotal {} file(s): {bytes} bytes sent", paths.len());
            }
            process::exit(0);
        }
        Err(e) => xy_fail(program_name, &e, "YModem"),
    }
}

fn do_ymodem_receive(program_name: &str, config: &ReceiverConfig) -> ! {
    let (quiet, verbosity) = (config.quiet, config.verbosity);
    let guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }
    let stdin_fd = stdin();
    let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
    let mut out = stdout().lock();
    let result = rzsz::ymodem::ymodem_receive_with_protection(
        &mut reader, &mut out, &config.output_dir, quiet, verbosity, config.protect,
    );
    if let Err(ref e) = result {
        if guard.is_some() && !rzsz::xmodem::is_user_abort(e) { common::stop_sender(&mut out); }
    }
    drop(out); drop(reader); drop(guard);
    match result {
        Ok((files, total_bytes)) => {
            if !quiet {
                if verbosity == 0 {
                    for f in &files { eprintln!("\rreceived: {f}"); }
                }
                eprintln!("\rTotal {} file(s): {total_bytes} bytes received", files.len());
            }
            process::exit(0);
        }
        Err(e) => xy_fail(program_name, &e, "YModem"),
    }
}

fn do_send(program_name: &str, files: &[String], config: &SenderConfig) -> ! {
    let guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }

    let exit_code = {
        let stdin_fd = stdin();
        let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
        let mut out = stdout().lock();
        let mut session = Session::new();

        if config.escape_ctrl {
            session.escape_all_ctrl = true;
        }
        if config.escape_ctrl || config.turbo {
            session.escape_table =
                rzsz::zmodem::escape::EscapeTable::new(config.escape_ctrl, config.turbo);
        }

        if let Err(e) = sender::get_receiver_init(&mut session, &mut reader, &mut out) {
            // C lsz: canit() so a terminal stuck in ZModem mode lets go
            let _ = session.encoder.send_cancel(&mut out);
            drop(out); drop(reader); drop(guard);
            eprintln!("\r{program_name}: {e}{}", no_zmodem_hint(&e));
            process::exit(exit_code_for(&e));
        }

        let total_size: u64 = files.iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len()).sum();

        let mut errors = 0;
        let mut bytes_left = total_size;
        let mut bytes_sent: u64 = 0; // this session: no resumed prefix
        for (idx, file_path) in files.iter().enumerate() {
            let files_left = files.len() - idx;
            let path = Path::new(file_path);
            match sender::send_file(
                &mut session, &mut reader, &mut out, path, config,
                files_left, bytes_left, None,
            ) {
                Ok(bytes) => {
                    if bytes > 0 && !config.quiet && config.verbosity > 0 {
                        eprintln!("\r{file_path}: {bytes} bytes sent");
                    }
                    bytes_left = bytes_left.saturating_sub(bytes);
                    bytes_sent += bytes;
                }
                Err(rzsz::zmodem::session::ZError::Io(e)) => {
                    // Local problem (unreadable file): skip it, keep going
                    eprintln!("\r{program_name}: {file_path}: {e}");
                    errors += 1;
                }
                Err(e) => {
                    // Protocol failure: abort the batch like C lsz (canit),
                    // otherwise the terminal keeps eating our output.
                    let _ = session.encoder.send_cancel(&mut out);
                    drop(out); drop(reader); drop(guard);
                    eprintln!("\r{program_name}: {file_path}: {e}");
                    process::exit(1);
                }
            }
        }

        let _ = sender::finish_session(&mut session, &mut reader, &mut out);
        if !config.quiet && errors == 0 {
            if config.verbosity == 0 {
                for f in files { eprintln!("\rsent: {f}") }
            }
            eprintln!("\rTotal {} file(s): {bytes_sent} bytes sent", files.len());
        }
        if errors > 0 { 1 } else { 0 }
    };

    drop(guard);
    process::exit(exit_code);
}

fn do_receive(program_name: &str, config: &ReceiverConfig) {
    // Minimal trigger for terminal emulators (Xshell, etc.) — must be before raw mode
    let _ = std::io::Write::write_all(&mut std::io::stdout(), b"rz\r\n");
    let _ = std::io::Write::flush(&mut std::io::stdout());

    let mut guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard { let _ = g.set_raw(); }

    let exit_code;
    {
        let stdin_fd = stdin();
        let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
        let mut out = stdout().lock();
        let mut session = Session::new();

        if config.escape_ctrl {
            session.escape_all_ctrl = true;
            session.escape_table =
                rzsz::zmodem::escape::EscapeTable::new(true, false);
        }

        exit_code = match receiver::receive_files(&mut session, &mut reader, &mut out, config) {
            Ok((ref files, total_bytes)) => {
                let names: Vec<String> = files.clone();
                drop(out); drop(reader); guard.take();
                if !config.quiet {
                    if config.verbosity == 0 {
                        for f in &names { eprintln!("\rreceived: {f}"); }
                    }
                    eprintln!("\rTotal {} file(s): {total_bytes} bytes received", names.len());
                }
                0
            }
            Err(ref e) => {
                match e {
                    // The sender has stopped already.
                    rzsz::zmodem::session::ZError::Cancelled => {}
                    // Nobody is sending: don't swallow what the user types.
                    rzsz::zmodem::session::ZError::Interrupted => {
                        let _ = session.encoder.send_cancel(&mut out);
                    }
                    _ => common::stop_sender(&mut out),
                }
                let msg = format!("\r{program_name}: {e}{}", no_zmodem_hint(e));
                let code = exit_code_for(e);
                drop(out); drop(reader); guard.take();
                eprintln!("{msg}");
                code
            }
        };
    }

    drop(guard);
    if exit_code != 0 { process::exit(exit_code); }
}
