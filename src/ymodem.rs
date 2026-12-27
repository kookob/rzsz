//! YModem protocol implementation.
//! YModem = XModem-1K with batch file transfer and file header (block 0).

use std::io::{self, Read, Write};
use std::fs::{self, File};
use std::os::unix::io::AsFd;
use std::path::Path;

use crate::serial::reader::ModemReader;
use crate::xmodem;
use crate::zmodem::crc::update_crc16;

const STX: u8 = 0x02;
const EOT: u8 = 0x04;
const CAN: u8 = 0x18;
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;
const WANTCRC: u8 = b'C';

const TIMEOUT_TENTHS: u32 = 100;
const RETRY_MAX: u32 = 10;

/// Send files using YModem batch protocol.
pub fn ymodem_send<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    files: &[&Path],
    quiet: bool,
    verbosity: u8,
) -> Result<u64, io::Error> {
    let mut total_bytes: u64 = 0;
    // Ctrl+C aborts only until the receiver's first 'C'/NAK.
    let mut abort_on_intr = true;

    for path in files {
        let metadata = fs::metadata(path)?;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unnamed".to_string());
        let file_size = metadata.len();

        // Wait for 'C' from receiver
        let use_crc = xmodem::wait_for_start(reader, abort_on_intr)?;
        abort_on_intr = false;

        // Send block 0: filename + size (send_block consumes the ACK)
        let header = build_ymodem_header(&file_name, file_size);
        xmodem::send_block(reader, out, &header, 0, use_crc)?;

        // After ACK'ing block 0, receiver sends 'C' to request data start
        let use_crc = xmodem::wait_for_start(reader, false)?;

        // Send file data using XModem-1K blocks (skip handshake)
        let bytes = xmodem::xmodem_send_blocks(reader, out, path, true, use_crc, quiet, verbosity)?;
        total_bytes += bytes;
    }

    // Send empty block 0 to end batch
    let use_crc = xmodem::wait_for_start(reader, abort_on_intr)?;
    let empty_header = vec![0u8; 128];
    xmodem::send_block(reader, out, &empty_header, 0, use_crc)?;

    Ok(total_bytes)
}

/// Receive files using YModem batch protocol.
pub fn ymodem_receive<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    output_dir: &Path,
    quiet: bool,
    verbosity: u8,
) -> Result<(Vec<String>, u64), io::Error> {
    ymodem_receive_with_protection(reader, out, output_dir, quiet, verbosity, false)
}

/// With protection enabled, cancel the batch if a file cannot be created exclusively.
pub fn ymodem_receive_with_protection<R: Read + AsFd, W: Write>(
    reader: &mut ModemReader<R>,
    out: &mut W,
    output_dir: &Path,
    quiet: bool,
    verbosity: u8,
    protect: bool,
) -> Result<(Vec<String>, u64), io::Error> {
    let mut received_files = Vec::new();
    let mut total_bytes: u64 = 0;

    let mut errors = 0u32;
    // Ctrl+C aborts only until the sender's first block arrives.
    let mut abort_on_intr = true;

    loop {
        // Send 'C' to request CRC mode
        out.write_all(&[WANTCRC])?;
        out.flush()?;

        // Receive block 0 (file header). Line noise is skipped; a timeout or
        // a damaged block just asks again (C lrz: wcrxpn/wcgetsec).
        let first = xmodem::wait_block_start(reader, abort_on_intr)?;
        if first.is_some() {
            abort_on_intr = false;
        }
        let block = match first {
            Some(EOT) => {
                // Repeated EOT: the sender missed our ACK. ACK it again.
                out.write_all(&[ACK])?;
                out.flush()?;
                continue;
            }
            Some(b) => receive_raw_block(reader, if b == STX { 1024 } else { 128 }, true),
            None => Err(io::Error::new(io::ErrorKind::TimedOut, "no file header")),
        };
        let (sectnum, header) = match block {
            Ok(v) => v,
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::InvalidData) => {
                errors += 1;
                if errors > RETRY_MAX {
                    return Err(e);
                }
                reader.purge();
                continue;
            }
            Err(e) => return Err(e),
        };
        errors = 0;

        // Validate that block 0 has sectnum == 0
        if sectnum != 0 {
            out.write_all(&[NAK])?;
            out.flush()?;
            continue;
        }

        // Parse filename from header
        let nul_pos = header.iter().position(|&b| b == 0).unwrap_or(0);
        if nul_pos == 0 {
            // Empty filename = end of batch
            out.write_all(&[ACK])?;
            out.flush()?;
            break;
        }

        let raw_name = String::from_utf8_lossy(&header[..nul_pos]).to_string();

        // Sanitize filename: extract basename only, reject traversal attempts
        let file_name = match Path::new(&raw_name).file_name() {
            Some(base) => {
                let s = base.to_string_lossy().to_string();
                if s.is_empty() || s == ".." || s.starts_with('/') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid filename in YModem header",
                    ));
                }
                s
            }
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid filename in YModem header",
                ));
            }
        };

        // Parse file size (after NUL)
        let size_str_end = header[nul_pos + 1..]
            .iter()
            .position(|&b| b == b' ' || b == 0)
            .unwrap_or(0);
        let file_size: u64 = if size_str_end > 0 {
            String::from_utf8_lossy(&header[nul_pos + 1..nul_pos + 1 + size_str_end])
                .parse()
                .unwrap_or(0)
        } else {
            0
        };

        let dest = output_dir.join(&file_name);

        // YModem has no per-file skip. Reserve the name before accepting
        // the header so a collision cancels the batch before data starts.
        let mut file = if protect {
            match File::create_new(&dest) {
                Ok(f) => Some(f),
                Err(e) => {
                    out.write_all(&[CAN, CAN])?;
                    out.flush()?;
                    return Err(io::Error::new(e.kind(), format!("{}: {e}", dest.display())));
                }
            }
        } else {
            None
        };

        out.write_all(&[ACK, WANTCRC])?;
        out.flush()?;
        let bytes = xmodem::receive_blocks_to(
            reader, out, (&dest, &mut file), true, quiet, verbosity, (file_size > 0).then_some(file_size),
        )?;

        // Truncate to actual file size if known (remove XModem padding)
        if file_size > 0 && bytes > file_size {
            file.expect("received data requires an open file").set_len(file_size)?;
            total_bytes += file_size;
        } else {
            total_bytes += bytes;
        }

        received_files.push(file_name);
    }

    Ok((received_files, total_bytes))
}

fn build_ymodem_header(filename: &str, filesize: u64) -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    let name_bytes = filename.as_bytes();
    let name_len = name_bytes.len().min(buf.len() - 1);
    buf[..name_len].copy_from_slice(&name_bytes[..name_len]);
    buf[name_len] = 0;

    let size_str = format!("{}", filesize);
    let size_bytes = size_str.as_bytes();
    let meta_start = name_len + 1;
    let meta_len = size_bytes.len().min(buf.len() - meta_start);
    buf[meta_start..meta_start + meta_len].copy_from_slice(&size_bytes[..meta_len]);

    buf
}

fn receive_raw_block<R: Read + AsFd>(
    reader: &mut ModemReader<R>,
    block_size: usize,
    use_crc: bool,
) -> Result<(u8, Vec<u8>), io::Error> {
    let sectnum = reader.read_byte(TIMEOUT_TENTHS)?;
    let complement = reader.read_byte(TIMEOUT_TENTHS)?;

    // Validate sector number and complement
    if sectnum.wrapping_add(complement) != 0xFF {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "block number complement mismatch",
        ));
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
    }

    Ok((sectnum, data))
}
