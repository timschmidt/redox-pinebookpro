//! fsd: serves a FAT, exFAT or ext2/3/4 volume as a scheme.
//!
//!     fsd [--ro] [--uid UID] [--gid GID] DISK SCHEME
//!
//! Started by mountd when a user mounts removable media. It stays in the
//! foreground and on SIGTERM writes everything back, marks the volume clean
//! and exits.

mod backend;
mod dev;
mod exfat;
mod ext4;
mod fat;
mod scheme;

use std::process;
use std::sync::atomic::{AtomicBool, Ordering};

use redox_scheme::scheme::{register_sync_scheme, SchemeState, SchemeSync};
use redox_scheme::{RequestKind, SignalBehavior, Socket};

use crate::backend::Backend;
use crate::dev::{BlockDev, Dev};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigterm(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn set_sigterm_handler() {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        action.sa_sigaction = on_sigterm as *const () as usize;
        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
    }
}

fn usage() -> ! {
    eprintln!("usage: fsd [--ro] [--uid UID] [--gid GID] DISK SCHEME");
    process::exit(2);
}

fn die(msg: String) -> ! {
    eprintln!("fsd: {msg}");
    process::exit(1);
}

fn main() {
    env_logger::init();

    let mut read_only = false;
    let mut uid = 0;
    let mut gid = 0;
    let mut positional = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ro" => read_only = true,
            "--uid" => uid = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--gid" => gid = args.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            _ if arg.starts_with('-') => usage(),
            _ => positional.push(arg),
        }
    }
    let [disk, name] = <[String; 2]>::try_from(positional).unwrap_or_else(|_| usage());

    let mut head = [0u8; 2048];
    let block = BlockDev::open(&disk, read_only)
        .or_else(|err| {
            // A write-protected card cannot be opened for writing.
            if read_only {
                Err(err)
            } else {
                read_only = true;
                BlockDev::open(&disk, true)
            }
        })
        .unwrap_or_else(|err| die(format!("cannot open {disk}: {err}")));
    let dev = Dev::new(block);
    if dev.size() < head.len() as u64 {
        die(format!("{disk} is too small"));
    }
    dev.read_at(0, &mut head)
        .unwrap_or_else(|err| die(format!("cannot read {disk}: {err}")));

    let backend: Box<dyn Backend> = if u16::from_le_bytes([head[1080], head[1081]]) == 0xEF53 {
        let fs = ext4::Ext4Fs::new(dev).unwrap_or_else(|err| die(format!("ext4: {err}")));
        log::info!("fsd: {disk}: ext4 {:?} (read-only)", fs.label());
        Box::new(fs)
    } else if &head[3..11] == b"EXFAT   " {
        let fs = exfat::ExFat::new(dev, read_only).unwrap_or_else(|err| die(format!("exFAT: {err}")));
        log::info!(
            "fsd: {disk}: exFAT {:?}{}",
            fs.label(),
            if fs.read_only() { " (read-only)" } else { "" }
        );
        Box::new(fs)
    } else if head[510] == 0x55 && head[511] == 0xAA && &head[3..11] != b"EXFAT   " && &head[3..11] != b"NTFS    " {
        let fs = fat::Fat::new(dev, read_only).unwrap_or_else(|err| die(format!("FAT: {err}")));
        log::info!("fsd: {disk}: FAT {:?}{}", fs.label(), if read_only { " (read-only)" } else { "" });
        Box::new(fs)
    } else {
        die(format!("{disk}: no supported file system"));
    };

    set_sigterm_handler();

    let socket = Socket::create().unwrap_or_else(|err| die(format!("cannot create scheme: {err}")));
    let mut scheme = scheme::FsScheme::new(name.clone(), backend, uid, gid);
    register_sync_scheme(&socket, &name, &mut scheme)
        .unwrap_or_else(|err| die(format!("cannot register {name}: {err}")));
    log::info!("fsd: {disk} mounted at /scheme/{name}");

    let mut state = SchemeState::new();
    while !STOP.load(Ordering::SeqCst) {
        let req = match socket.next_request(SignalBehavior::Interrupt) {
            Ok(Some(req)) => req,
            Ok(None) => break,
            Err(err) if err.errno == syscall::EINTR => continue,
            Err(err) => {
                log::error!("fsd: {name}: {err}");
                break;
            }
        };
        match req.kind() {
            RequestKind::Call(call) => {
                let response = call.handle_sync(&mut scheme, &mut state);
                match socket.write_response(response, SignalBehavior::Restart) {
                    Ok(true) => {}
                    _ => break,
                }
            }
            RequestKind::OnClose { id } => scheme.on_close(id),
            _ => {}
        }
    }

    scheme.shutdown();
    log::info!("fsd: {name} unmounted");
}
