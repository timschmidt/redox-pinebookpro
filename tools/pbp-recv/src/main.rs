//! `pbp-recv <device> [port]`: write disk image chunks received over TCP.
//!
//! Used to install Redox onto the Pinebook Pro eMMC from a system booted
//! from the SD card (see scripts/pbp-flash.py, the sending side). Listens
//! on 0.0.0.0:port (default 9000) and serves connections one at a time.
//!
//! Requests (all integers little endian):
//! - `W` offset:u64 len:u32 data[len] -> write data at offset
//! - `Z` offset:u64 len:u64           -> write zeros
//! - `H` offset:u64 len:u64           -> reply sha256 of the device range (32 bytes)
//! - `S`                              -> flush; reply status
//! - `Q`                              -> reply status, exit
//!
//! Status replies are one byte: 0 if every write so far succeeded, 1 otherwise.
//! Offsets and lengths must be multiples of 512 bytes. The block driver
//! itself refuses writes to protected areas (the eMMC boot loader); such
//! errors are reported and make the status nonzero.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::process::ExitCode;

use sha2::{Digest, Sha256};

const ALIGN: u64 = 512;
const MAX_CHUNK: usize = 16 << 20;
const IO_CHUNK: usize = 1 << 20;

struct Dev {
    file: File,
    errors: u64,
    written: u64,
}

impl Dev {
    fn write_at(&mut self, offset: u64, data: &[u8]) {
        let result = self
            .file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.write_all(data));
        match result {
            Ok(()) => self.written += data.len() as u64,
            Err(err) => {
                self.errors += 1;
                eprintln!("pbp-recv: write of {} bytes at {offset} failed: {err}", data.len());
            }
        }
    }

    fn hash(&mut self, offset: u64, len: u64) -> io::Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; IO_CHUNK];
        self.file.seek(SeekFrom::Start(offset))?;
        let mut left = len;
        while left > 0 {
            let n = left.min(IO_CHUNK as u64) as usize;
            self.file.read_exact(&mut buf[..n])?;
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        Ok(hasher.finalize().into())
    }

    fn status(&self) -> u8 {
        u8::from(self.errors != 0)
    }
}

fn read_u64(s: &mut TcpStream) -> io::Result<u64> {
    let mut b = [0u8; 8];
    s.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_u32(s: &mut TcpStream) -> io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn aligned(offset: u64, len: u64) -> io::Result<()> {
    if offset % ALIGN != 0 || len % ALIGN != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unaligned request {offset}+{len}"),
        ));
    }
    Ok(())
}

/// Serve one connection. Returns true when asked to quit.
fn serve(dev: &mut Dev, mut s: TcpStream) -> io::Result<bool> {
    let mut buf = vec![0u8; MAX_CHUNK];
    let zeros = vec![0u8; IO_CHUNK];
    loop {
        let mut op = [0u8; 1];
        match s.read_exact(&mut op) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(err) => return Err(err),
        }
        match op[0] {
            b'W' => {
                let offset = read_u64(&mut s)?;
                let len = read_u32(&mut s)? as usize;
                if len > MAX_CHUNK {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "chunk too large"));
                }
                aligned(offset, len as u64)?;
                s.read_exact(&mut buf[..len])?;
                dev.write_at(offset, &buf[..len]);
            }
            b'Z' => {
                let offset = read_u64(&mut s)?;
                let len = read_u64(&mut s)?;
                aligned(offset, len)?;
                let mut done = 0;
                while done < len {
                    let n = (len - done).min(IO_CHUNK as u64) as usize;
                    dev.write_at(offset + done, &zeros[..n]);
                    done += n as u64;
                }
            }
            b'H' => {
                let offset = read_u64(&mut s)?;
                let len = read_u64(&mut s)?;
                let digest = dev.hash(offset, len).unwrap_or_else(|err| {
                    eprintln!("pbp-recv: read back of {len} bytes at {offset} failed: {err}");
                    [0u8; 32]
                });
                s.write_all(&digest)?;
            }
            b'S' => {
                if let Err(err) = dev.file.sync_all() {
                    eprintln!("pbp-recv: sync failed: {err}");
                    dev.errors += 1;
                }
                s.write_all(&[dev.status()])?;
            }
            b'Q' => {
                let _ = dev.file.sync_all();
                s.write_all(&[dev.status()])?;
                return Ok(true);
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unknown request {other:#x}"),
                ))
            }
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: pbp-recv <device> [port]");
        return ExitCode::FAILURE;
    };
    let port: u16 = args.next().and_then(|p| p.parse().ok()).unwrap_or(9000);
    let file = match OpenOptions::new().read(true).write(true).open(&path) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("pbp-recv: cannot open {path}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut dev = Dev {
        file,
        errors: 0,
        written: 0,
    };
    let listener = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("pbp-recv: cannot listen on port {port}: {err}");
            return ExitCode::FAILURE;
        }
    };
    println!("pbp-recv: writing to {path}, listening on port {port}");
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(err) => {
                eprintln!("pbp-recv: accept failed: {err}");
                continue;
            }
        };
        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        println!("pbp-recv: connection from {peer}");
        match serve(&mut dev, stream) {
            Ok(true) => break,
            Ok(false) => println!("pbp-recv: {peer} disconnected"),
            Err(err) => eprintln!("pbp-recv: connection error: {err}"),
        }
    }
    println!(
        "pbp-recv: done, {} bytes written, {} errors",
        dev.written, dev.errors
    );
    if dev.errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
