use nix::{libc, sys::termios};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    low_level,
};
use std::io;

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
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &original);
                let _ = low_level::emulate_default_handler(signal);
            })?;
        }
    }
    Ok(())
}
