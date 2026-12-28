//! rrz — receive files with X/Y/ZModem protocol.
//! Part of the rzsz package, a Rust rewrite of lrzsz.

mod common;

use std::env;
use std::io::{stdin, stdout};
use std::path::PathBuf;
use std::process;

use rzsz::serial::reader::ModemReader;
use rzsz::serial::terminal::TerminalGuard;
use rzsz::zmodem::session::Session;
use rzsz::receiver::{self, ReceiverConfig};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_usage(program_name: &str) {
    eprintln!("Usage: {} [options]", program_name);
    eprintln!("Receive file(s) with X/Y/ZModem protocol.\n");
    eprintln!("Options:");
    eprintln!("  -v, --verbose       increase verbosity (repeatable)");
    eprintln!("  -q, --quiet         quiet mode");
    eprintln!("  -b, --binary        binary receive mode");
    eprintln!("  -a, --ascii         ASCII receive mode");
    eprintln!("  -e, --escape        escape all control characters");
    eprintln!("  -r, --resume        resume interrupted transfer (crash recovery)");
    eprintln!("  -y, --overwrite     overwrite existing files");
    eprintln!("  -p, --protect       protect existing files (don't overwrite)");
    eprintln!("  -j, --junk-path     junk pathname (save to current dir only)");
    eprintln!("  -R, --restricted    restricted mode (no .. in paths)");
    eprintln!("  -U, --unrestrict    disable restricted mode");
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
        .unwrap_or("rrz");

    let quiet = args.iter().skip(1).any(|a| {
        a == "-q" || a == "--quiet"
            || (a.starts_with('-') && !a.starts_with("--") && a.contains('q'))
    });

    let verbosable = args.iter().skip(1).any(|a| {
        a == "-v" || a == "--verbose"
            || (a.starts_with('-') && !a.starts_with("--") && a.contains('v'))
    });

    // Detect protocol from argv[0]
    let protocol = match program_name {
        "rrb" | "lrb" | "rb" => "ymodem",
        "rrx" | "lrx" | "rx" => "xmodem",
        _ => "zmodem",
    };

    if protocol == "xmodem" {
        // XModem receive: needs a destination filename argument
        let dest = args.iter().skip(1).find(|s| !s.starts_with('-')).map(|s| s.as_str()).unwrap_or("xmodem.out");
        let _guard = TerminalGuard::new(0).ok();
        if let Some(ref guard) = _guard { let _ = guard.set_raw(); }
        let stdin_fd = stdin();
        let mut reader = rzsz::serial::reader::ModemReader::new(stdin_fd.lock(), 16384);
        let mut out = stdout().lock();
        let result = rzsz::xmodem::xmodem_receive(&mut reader, &mut out, &PathBuf::from(dest), true, quiet,
                                                  if verbosable {1} else {0});
        if let Err(ref e) = result {
            if _guard.is_some() && !rzsz::xmodem::is_user_abort(e) { common::stop_sender(&mut out); }
        }
        drop(out);
        drop(reader);
        drop(_guard);
        match result {
            Ok(bytes) => {
                if !quiet {
                    if !verbosable {
                        eprintln!("\rreceived: {dest}");
                    }
                    eprintln!("\rTotal 1 file(s): {bytes} bytes received");
                }
            }
            Err(e) => { eprintln!("\r{program_name}: {e}"); process::exit(1); }
        }
        process::exit(0);
    }
    if protocol == "ymodem" {
        let quiet = args.iter().skip(1).any(|a| {
            a == "-q" || a == "--quiet"
                || (a.starts_with('-') && !a.starts_with("--") && a.contains('q'))
        });
        let mut protect = false;
        for arg in args.iter().skip(1).take_while(|a| *a != "--") {
            match arg.as_str() {
                "--protect" => protect = true,
                "--overwrite" => protect = false,
                a if a.starts_with('-') && !a.starts_with("--") => {
                    for flag in a[1..].chars() {
                        match flag {
                            'p' => protect = true,
                            'y' => protect = false,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        let _guard = TerminalGuard::new(0).ok();
        if let Some(ref guard) = _guard { let _ = guard.set_raw(); }
        let stdin_fd = stdin();
        let mut reader = rzsz::serial::reader::ModemReader::new(stdin_fd.lock(), 16384);
        let mut out = stdout().lock();
        let result = rzsz::ymodem::ymodem_receive_with_protection(
            &mut reader, &mut out, &PathBuf::from("."), quiet, u8::from(verbosable), protect,
        );
        if let Err(ref e) = result {
            if _guard.is_some() && !rzsz::xmodem::is_user_abort(e) { common::stop_sender(&mut out); }
        }
        drop(out);
        drop(reader);
        drop(_guard);
        match result {
            Ok((files, total_bytes)) => {
                if !quiet {
                    if !verbosable {
                        for f in &files { eprintln!("\rreceived: {f}"); }
                    }
                    eprintln!("\rTotal {} file(s): {total_bytes} bytes received", files.len());
                }
            }
            Err(e) => { eprintln!("\r{program_name}: {e}"); process::exit(1); }
        }
        process::exit(0);
    }

    // Parse command-line options
    let mut config = ReceiverConfig {
        output_dir: PathBuf::from("."),
        ..Default::default()
    };
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            break;
        }
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage(program_name);
                process::exit(0);
            }
            "--version" => {
                eprintln!("{} {}", program_name, VERSION);
                process::exit(0);
            }
            "-v" | "--verbose" => {
                config.verbosity = config.verbosity.saturating_add(1);
            }
            "-q" | "--quiet" => {
                config.quiet = true;
            }
            "-b" | "--binary" => {
                config.binary = true;
                config.ascii = false;
            }
            "-a" | "--ascii" => {
                config.ascii = true;
                config.binary = false;
            }
            "-e" | "--escape" => {
                config.escape_ctrl = true;
            }
            "-r" | "--resume" => {
                config.resume = true;
            }
            "-y" | "--overwrite" => {
                config.protect = false; config.rename = false;
                config.protect = false;
            }
            "-p" | "--protect" => {
                config.protect = true;
                config.rename = true;
            }
            "-j" | "--junk-path" => {
                config.junk_path = true;
            }
            "-R" | "--restricted" => {
                config.restricted = true;
            }
            "-U" | "--unrestrict" => {
                config.restricted = false;
            }
            // C lrz compatibility: accept options that terminal emulators may pass
            "-E" | "--rename" => {
                config.rename = true; // rename = don't clobber, closest equivalent
            }
            "-n" | "--newer" | "-N" | "--newer-or-longer" => {} // accept silently
            "-c" | "--with-crc" | "-C" | "--allow-commands" => {} // accept silently
            "-D" | "--null" | "-t" | "--timeout" | "-w" | "--windowsize"
            | "-B" | "--bufsize" | "-O" | "--disable-timeout"
            | "-s" | "--stop-at" | "-S" | "--timesync"
            | "-m" | "--min-bps" | "-M" | "--min-bps-time"
            | "--syslog" | "--syslog-facility" | "--syslog-severity"
            | "--log-level" | "--delay-startup" => {
                // Options that take a value — skip next arg too
                i += 1;
            }
            other if other.starts_with('-') && !other.starts_with("--") && other.len() > 2 => {
                // Handle combined short options like -vvbEe
                let chars: Vec<char> = other[1..].chars().collect();
                for ch in chars {
                    match ch {
                        'v' => config.verbosity = config.verbosity.saturating_add(1),
                        'q' => config.quiet = true,
                        'b' => { config.binary = true; config.ascii = false; }
                        'a' => { config.ascii = true; config.binary = false; }
                        'e' => config.escape_ctrl = true,
                        'r' => config.resume = true,
                        'y' => { config.protect = false; config.rename = false; config.protect = false; }
                        'p' => { config.protect = true; config.rename = true; }
                        'j' => config.junk_path = true,
                        'R' => config.restricted = true,
                        'U' => config.restricted = false,
                        'E' => config.rename = true, // rename mode
                        'n' | 'N' | 'c' | 'C' | 'D' | 'O' | 'S' | 'u' => {} // accept silently
                        'h' => {
                            print_usage(program_name);
                            process::exit(0);
                        }
                        _ => {} // silently ignore unknown short options for compat
                    }
                }
            }
            _ if arg.starts_with("--") => {} // silently ignore unknown long options
            _ => {} // silently ignore positional arguments (compat with lrz)
        }
        i += 1;
    }

    // Output "rz waiting to receive." BEFORE raw mode so terminal emulators
    // (Xshell, iTerm2, SecureCRT) can detect ZModem and enter transfer mode.
    {
        use std::io::Write;
        let mut out = stdout().lock();
        let _ = out.write_all(b"rz waiting to receive.\r\n");
        let _ = out.flush();
    }

    // Set up terminal — must be restored before exit
    let mut guard = TerminalGuard::new(0).ok();
    if let Some(ref g) = guard {
        let _ = g.set_raw();
    }

    let exit_code;
    {
        let stdin_fd = stdin();
        let mut reader = ModemReader::new(stdin_fd.lock(), 16384);
        let mut out = stdout().lock();
        let mut session = Session::new();

        if config.escape_ctrl {
            session.escape_all_ctrl = true;
            session.escape_table = rzsz::zmodem::escape::EscapeTable::new(true, false);
        }

        exit_code = match receiver::receive_files(&mut session, &mut reader, &mut out, &config) {
            Ok((ref files, total_bytes)) => {
                // Store file list, will print after terminal restore
                let names: Vec<String> = files.clone();
                drop(out);
                drop(reader);
                // Restore terminal before printing
                guard.take();
                if !config.quiet {
                    if config.verbosity == 0 {
                        for f in &names {
                            eprintln!("\rreceived: {f}");
                        }
                    }
                    eprintln!("\rTotal {} file(s): {total_bytes} bytes received", names.len());
                }
                0
            }
            Err(ref e) => {
                // See zz.rs: the sender has stopped, or never started.
                if !matches!(e, rzsz::zmodem::session::ZError::Cancelled
                    | rzsz::zmodem::session::ZError::Interrupted) {
                    common::stop_sender(&mut out);
                }
                let msg = format!("{program_name}: {e}");
                drop(out);
                drop(reader);
                guard.take();
                eprintln!("{msg}");
                1
            }
        };
    }

    // Ensure terminal is restored (guard may already be dropped via .take())
    drop(guard);
    if exit_code != 0 {
        process::exit(exit_code);
    }
}
