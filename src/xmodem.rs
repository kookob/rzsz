//! XModem protocol implementation.
//! Supports 128-byte and 1024-byte (XModem-1K) blocks with CRC-16 or checksum.

use std::io::{self, Read, Write, BufReader};
use std::fs::File;
use std::os::unix::io::AsFd;
use std::path::Path;

use crate::serial::reader::ModemReader;
use crate::progress::{Progress, TransferDirection};
use crate::serial::StatusWriter;
use crate::zmodem::crc::update_crc16;

// Protocol bytes
const SOH: u8 = 0x01;   // Start of 128-byte block
const STX: u8 = 0x02;   // Start of 1024-byte block
const EOT: u8 = 0x04;   // End of transmission
const ACK: u8 = 0x06;   // Acknowledge
const NAK: u8 = 0x15;   // Negative acknowledge
const CAN: u8 = 0x18;   // Cancel
const INTR: u8 = 0x03;  // Ctrl+C (raw mode: ISIG is off, so it arrives as a byte)
const WANTCRC: u8 = b'C'; // Request CRC mode

const RETRY_MAX: u32 = 10;
const TIMEOUT_TENTHS: u32 = 100; // 10 seconds

/// Stray bytes tolerated in one wait before it counts as a failed attempt.
/// On a pty the protocol shares the line with whatever the other side
/// prints (shell output, stderr messages), so noise is normal, not fatal.
const GARBAGE_MAX: u32 = 1024;

/// The receiver's answer to a block, EOT or our wait for a start signal.
#[derive(Debug, PartialEq)]
pub(crate) enum Reply {
    Ack,
    Nak,
    WantCrc,
    /// Timed out, or nothing but line noise for GARBAGE_MAX bytes.
    Silent,
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "cancelled")
}

/// Ctrl+C before the peer sent anything: almost always a terminal without
/// X/YModem support that just sits there. Wrapped in `io::Error::other` so
/// it can be told apart: `ErrorKind::Interrupted` would be retried away by
/// std helpers such as `read_exact`.
#[derive(Debug)]
struct UserAbort;

impl std::fmt::Display for UserAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("interrupted by user")
    }
}

impl std::error::Error for UserAbort {}

fn user_abort() -> io::Error {
    io::Error::other(UserAbort)
}

/// True if `e` is the Ctrl+C abort raised while waiting for the peer.
pub fn is_user_abort(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<UserAbort>())
}

/// Wait for ACK, NAK or 'C'. Anything else is line noise and is skipped
/// without consuming a retry (C lsz: wcputsec/getnak); CAN CAN cancels.
/// With `abort_on_intr` (the peer has not answered yet), a bare Ctrl+C is
/// the user giving up.
pub(crate) fn read_reply<R: Read + AsFd>(
    reader: &mut ModemReader<R>,
    abort_on_intr: bool,
) -> io::Result<Reply> {
    let mut last = 0u8;
    for _ in 0..GARBAGE_MAX {
        let c = match reader.read_byte(TIMEOUT_TENTHS) {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(Reply::Silent),
            Err(e) => return Err(e),
        };
        match c {
            ACK => return Ok(Reply::Ack),
            NAK => return Ok(Reply::Nak),
            WANTCRC => return Ok(Reply::WantCrc),
            CAN if last == CAN => return Err(cancelled()),
            INTR if abort_on_intr => return Err(user_abort()),
            _ => last = c,
        }
    }
    Ok(Reply::Silent)
}

/// Wait for the first byte of a block (SOH/STX) or EOT, skipping line
/// noise. Returns None on timeout or a noise flood; CAN CAN cancels.
/// `abort_on_intr`: see `read_reply`. Never set once data is flowing,
/// where 0x03 is just a data byte.
pub(crate) fn wait_block_start<R: Read + AsFd>(
    reader: &mut ModemReader<R>,
    abort_on_intr: bool,
) -> io::Result<Option<u8>> {
    let mut last = 0u8;
    for _ in 0..GARBAGE_MAX {
        let c = match reader.read_byte(TIMEOUT_TENTHS) {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(None),
            Err(e) => return Err(e),
        };
        match c {
            SOH | STX | EOT => return Ok(Some(c)),
            CAN if last == CAN => return Err(cancelled()),
            INTR if abort_on_intr => return Err(user_abort()),
            _ => last = c,
        }
    }
    Ok(None)
}

/// Result of receiving a single block.
enum BlockResult {
    /// New data block received.
    Data(Vec<u8>),
    /// Duplicate of the previous block (ACK but do not advance).
    Duplicate,
}

/// Send a file using XModem protocol.
pub fn xmodem_send<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    path: &Path,
    use_1k: bool,
    quiet: bool,
    verbosity: u8,
) -> Result<u64, io::Error> {
    // Wait for NAK or 'C' from receiver
    let use_crc = wait_for_start(reader, true)?;

    xmodem_send_blocks(reader, out, path, use_1k, use_crc, quiet, verbosity)
}

/// Send file data as XModem blocks without performing the initial handshake.
///
/// The caller is responsible for negotiating the start signal (C/NAK) and
/// passing the resulting `use_crc` flag.
pub fn xmodem_send_blocks<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    path: &Path,
    use_1k: bool,
    use_crc: bool,
    quiet: bool,
    verbosity: u8,
) -> Result<u64, io::Error> {
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut file = BufReader::new(file);

    let block_size: usize = if use_1k { 1024 } else { 128 };
    let mut buf = vec![0x1Au8; block_size]; // Pad with SUB (^Z)
    let mut sectnum: u8 = 1;
    let mut bytes_sent: u64 = 0;
    let mut progress = Progress::new(path, TransferDirection::Send, Some(file_size), 0, quiet, verbosity);

    loop {
        // Fill buffer from file
        buf.fill(0x1A); // Pad with SUB
        let n = read_full(&mut file, &mut buf)?;
        if n == 0 {
            break;
        }

        // Send block with retries
        send_block(reader, out, &buf, sectnum, use_crc)?;

        bytes_sent += n as u64;
        progress.update(bytes_sent, false);
        sectnum = sectnum.wrapping_add(1);
    }

    // Send EOT
    for _ in 0..RETRY_MAX {
        out.write_all(&[EOT])?;
        out.flush()?;
        if read_reply(reader, false)? == Reply::Ack {
            // C lsz does vchar('\r') to stderr after every file (wcs(), even
            // with -q, since syslog is on by default). On a pty that byte
            // reaches the receiver: C lrb waits ~1 s for the line to go idle
            // before asking for the next header (wcrxpn: READLINE_PF(1)),
            // and the '\r' cuts that wait short.
            let _ = StatusWriter::new().write_all(b"\r");
            progress.finish(bytes_sent);
            if bytes_sent > 0 && !quiet && verbosity > 0 {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned())
                               .unwrap_or_else(|| path.display().to_string());
                eprintln!("\r{}: {bytes_sent} bytes sent", name);
            }
            return Ok(bytes_sent);
        }
    }

    Err(io::Error::new(io::ErrorKind::TimedOut, "EOT not acknowledged"))
}

/// Receive a file using XModem protocol.
pub fn xmodem_receive<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    dest: &Path,
    use_crc: bool,
    quiet: bool,
    verbosity: u8,
) -> Result<u64, io::Error> {
    // Send NAK or 'C' to initiate transfer
    let start_byte = if use_crc { WANTCRC } else { NAK };
    out.write_all(&[start_byte])?;
    out.flush()?;

    // Ctrl+C still aborts here: nothing has arrived yet (see receive_blocks).
    let progress = Progress::new(dest, TransferDirection::Receive, None, 0, quiet, verbosity);
    let result = receive_blocks(reader, out, dest, use_crc, true, progress, &mut None);
    report_received(dest, None, quiet, verbosity, &result);
    result
}

/// Receive file data as XModem blocks without sending the initial C/NAK handshake.
///
/// The caller is responsible for sending the start signal before calling this
/// function. `total` is the size the sender announced (YModem header), if any.
pub fn xmodem_receive_blocks<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    dest: &Path,
    use_crc: bool,
    quiet: bool,
    verbosity: u8,
    total: Option<u64>,
) -> Result<u64, io::Error> {
    receive_blocks_to(reader, out, (dest, &mut None), use_crc, quiet, verbosity, total)
}

// YModem can reserve a file before ACK and trim padding on the same handle.
pub(crate) fn receive_blocks_to<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    (dest, file): (&Path, &mut Option<File>),
    use_crc: bool,
    quiet: bool,
    verbosity: u8,
    total: Option<u64>,
) -> Result<u64, io::Error> {
    let progress = Progress::new(dest, TransferDirection::Receive, total, 0, quiet, verbosity);
    let result = receive_blocks(reader, out, dest, use_crc, false, progress, file);
    report_received(dest, total, quiet, verbosity, &result);
    result
}

/// `-v` per-file line. The last block is padded to the block size, so
/// with an announced size report that (or less if the file came up short).
fn report_received(
    dest: &Path,
    total: Option<u64>,
    quiet: bool,
    verbosity: u8,
    result: &Result<u64, io::Error>,
) {
    if let Ok(bytes_received) = *result {
        if bytes_received > 0 && !quiet && verbosity > 0 {
            let name = dest.file_name().map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dest.display().to_string());
            let bytes = total.map_or(bytes_received, |t| t.min(bytes_received));
            eprintln!("\r{name}: {bytes} bytes received");
        }
    }
}

/// `abort_on_intr`: Ctrl+C aborts until the sender's first block arrives.
/// The file is only created then, so an aborted `rx file` leaves an
/// existing file untouched.
fn receive_blocks<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    dest: &Path,
    use_crc: bool,
    abort_on_intr: bool,
    mut progress: Progress,
    file: &mut Option<File>,
) -> Result<u64, io::Error> {
    let mut sectnum: u8 = 1;
    let mut bytes_received: u64 = 0;
    let mut errors = 0u32;

    loop {
        let first = match wait_block_start(reader, abort_on_intr && file.is_none())? {
            Some(b) => b,
            None => {
                errors += 1;
                if errors > RETRY_MAX {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "no data from sender"));
                }
                out.write_all(&[NAK])?;
                out.flush()?;
                continue;
            }
        };
        errors = 0;
        let file = match file {
            Some(ref mut f) => f,
            None => file.insert(File::create(dest)?),
        };

        match first {
            SOH | STX => {
                let block_size = if first == STX { 1024 } else { 128 };
                match receive_block(reader, block_size, sectnum, use_crc) {
                    Ok(BlockResult::Data(data)) => {
                        file.write_all(&data)?;
                        bytes_received += data.len() as u64;
                        progress.update(bytes_received, false);
                        sectnum = sectnum.wrapping_add(1);
                        out.write_all(&[ACK])?;
                        out.flush()?;
                    }
                    Ok(BlockResult::Duplicate) => {
                        // ACK but do not advance sectnum or byte counter
                        out.write_all(&[ACK])?;
                        out.flush()?;
                    }
                    Err(_) => {
                        // Flush remaining bytes and NAK
                        reader.purge();
                        out.write_all(&[NAK])?;
                        out.flush()?;
                    }
                }
            }
            _ => {
                // EOT (wait_block_start returns nothing else)
                out.write_all(&[ACK])?;
                out.flush()?;
                progress.finish(bytes_received);
                break;
            }
        }
    }

    Ok(bytes_received)
}

/// Wait for the receiver's start signal: Ok(true) for 'C' (CRC), Ok(false)
/// for NAK (checksum). Line noise does not count against the retries.
/// `abort_on_intr`: only for the very first wait of a session.
pub(crate) fn wait_for_start<R: Read + AsFd>(
    reader: &mut ModemReader<R>,
    abort_on_intr: bool,
) -> Result<bool, io::Error> {
    for _ in 0..RETRY_MAX {
        match read_reply(reader, abort_on_intr)? {
            Reply::WantCrc => return Ok(true),
            Reply::Nak => return Ok(false),
            Reply::Ack | Reply::Silent => continue,
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "no start signal"))
}

/// Send one block (STX for 1024 bytes, SOH for 128) until it is ACKed.
pub(crate) fn send_block<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    data: &[u8],
    sectnum: u8,
    use_crc: bool,
) -> Result<(), io::Error> {
    let header_byte = if data.len() > 128 { STX } else { SOH };

    for _ in 0..RETRY_MAX {
        out.write_all(&[header_byte, sectnum, !sectnum])?;
        out.write_all(data)?;

        if use_crc {
            let mut crc: u16 = 0;
            for &b in data {
                crc = update_crc16(crc, b);
            }
            crc = update_crc16(update_crc16(crc, 0), 0);
            out.write_all(&[(crc >> 8) as u8, crc as u8])?;
        } else {
            let checksum: u8 = data.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
            out.write_all(&[checksum])?;
        }
        out.flush()?;

        if read_reply(reader, false)? == Reply::Ack {
            return Ok(());
        }
    }
    Err(io::Error::other("too many retries"))
}

fn receive_block<R: Read + AsFd>(
    reader: &mut ModemReader<R>,
    block_size: usize,
    expected_sectnum: u8,
    use_crc: bool,
) -> Result<BlockResult, io::Error> {
    let sectnum = reader.read_byte(TIMEOUT_TENTHS)?;
    let complement = reader.read_byte(TIMEOUT_TENTHS)?;

    if sectnum.wrapping_add(complement) != 0xFF {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad sector number"));
    }

    let mut data = vec![0u8; block_size];
    for item in data.iter_mut() {
        *item = reader.read_byte(TIMEOUT_TENTHS)?;
    }

    if use_crc {
        let crc_hi = reader.read_byte(TIMEOUT_TENTHS)?;
        let crc_lo = reader.read_byte(TIMEOUT_TENTHS)?;
        let mut crc: u16 = 0;
        for &b in &data {
            crc = update_crc16(crc, b);
        }
        crc = update_crc16(crc, crc_hi);
        crc = update_crc16(crc, crc_lo);
        if crc != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "CRC error"));
        }
    } else {
        let recv_checksum = reader.read_byte(TIMEOUT_TENTHS)?;
        let calc_checksum: u8 = data.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        if recv_checksum != calc_checksum {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "checksum error"));
        }
    }

    if sectnum != expected_sectnum {
        if sectnum == expected_sectnum.wrapping_sub(1) {
            // Duplicate block — ACK and ignore
            return Ok(BlockResult::Duplicate);
        }
        return Err(io::Error::new(io::ErrorKind::InvalidData, "out of sequence"));
    }

    Ok(BlockResult::Data(data))
}

fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}
