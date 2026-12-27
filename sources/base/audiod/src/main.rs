//! The audio daemon for RedoxOS.
use std::mem::MaybeUninit;
use std::ptr::addr_of_mut;
use std::sync::{Arc, Condvar, Mutex};
use std::{process, thread};

use anyhow::Context;
use audiod::AudioChunk;
use daemon::SchemeDaemon;
use ioslice::IoSlice;
use libredox::error::Result;
use libredox::{flag, Fd};
use redox_scheme::Socket;
use scheme_utils::ReadinessBased;

use self::scheme::{AudioScheme, AudioSchemeInner};

mod scheme;

extern "C" fn sigusr_handler(_sig: usize) {}

#[expect(
    dead_code,
    reason = "temporarily unused until crackling fixed when using ring"
)]
fn uring_thread(inner_mutex: Arc<Mutex<AudioSchemeInner>>, pid: usize, shm_fd: Fd) -> Result<()> {
    let mut ring = redox_rings::user::Producer::<AudioChunk>::from_fd(shm_fd, false, None)?;
    loop {
        let buffer = {
            let mut inner = inner_mutex.lock().unwrap();
            inner.buffer().unwrap_or([(0, 0); audiod::HW_BUFFER_SIZE])
        };
        // Wake up the scheme thread
        libredox::call::kill(pid, libredox::flag::SIGUSR1 as u32)?;

        loop {
            match ring.push(buffer) {
                Ok(_) => {
                    break;
                }
                Err(_) => {
                    thread::sleep(std::time::Duration::from_micros(100));
                }
            }
        }
    }
}

/// Mixes the handles' samples and writes them to the hardware driver.
///
/// With `may_idle` (the driver plays silence on an underrun) it waits while
/// no handle has samples: writing silence nonstop kept this thread and the
/// driver (which follows the DMA closely while blocks are queued) awake for
/// nothing. It keeps running while recording: each pass wakes the scheme
/// thread, which retries pending record reads. Other drivers loop their last blocks on an underrun, so they
/// are always fed, with silence when nothing plays.
fn scheme_thread(
    inner_mutex: Arc<Mutex<AudioSchemeInner>>,
    queued: Arc<Condvar>,
    may_idle: bool,
    pid: usize,
    hw_file: Fd,
) -> Result<()> {
    loop {
        let buffer = {
            let mut inner = inner_mutex.lock().unwrap();
            loop {
                match inner.buffer() {
                    Some(buffer) => break buffer,
                    None if may_idle && !inner.recording() => {
                        inner = queued.wait(inner).unwrap()
                    }
                    None => break [(0, 0); audiod::HW_BUFFER_SIZE],
                }
            }
        };
        // Wake up the scheme thread
        libredox::call::kill(pid, libredox::flag::SIGUSR1 as u32)?;

        let buffer_u8 = unsafe {
            core::slice::from_raw_parts(buffer.as_ptr() as *const u8, size_of_val(&buffer))
        };

        hw_file.write(buffer_u8)?;
    }
}

fn daemon(daemon: SchemeDaemon) -> anyhow::Result<()> {
    // Handle signals from the hw thread

    let new_sigaction = unsafe {
        let mut sigaction = MaybeUninit::<libc::sigaction>::uninit();
        addr_of_mut!((*sigaction.as_mut_ptr()).sa_flags).write(0);
        libc::sigemptyset(addr_of_mut!((*sigaction.as_mut_ptr()).sa_mask));
        addr_of_mut!((*sigaction.as_mut_ptr()).sa_sigaction)
            .write(sigusr_handler as *const () as usize);
        sigaction.assume_init()
    };
    libredox::call::sigaction(flag::SIGUSR1, Some(&new_sigaction), None)?;

    let pid = libredox::call::getpid()?;

    let hw_file = Fd::open("/scheme/audiohw", flag::O_WRONLY | flag::O_CLOEXEC, 0)?;
    // For opening the driver's capture file later; drivers without one
    // fail that open, and recording then reports the error.
    let hw_dir = Fd::open("/scheme/audiohw", flag::O_RDONLY | flag::O_CLOEXEC, 0).ok();
    let may_idle = hw_dir.as_ref().is_some_and(|dir| {
        dir.openat("underrun-silent", flag::O_RDONLY | flag::O_CLOEXEC, 0)
            .is_ok()
    });

    let socket = Socket::create().context("failed to create scheme")?;

    let mut scheme = AudioScheme::new(hw_dir);

    daemon.ready_sync_scheme(&socket, &mut scheme).unwrap();

    // Enter a constrained namespace
    let ns = libredox::call::mkns(&[
        IoSlice::new(b"memory"),
        IoSlice::new(b"rand"), // for HashMap
    ])
    .context("failed to make namespace")?;
    libredox::call::setns(ns).context("failed to set namespace")?;

    // Spawn a thread to mix and send audio data
    let inner_thread = scheme.inner.clone();
    let queued = scheme.queued.clone();

    let _join_handle =
        thread::spawn(move || scheme_thread(inner_thread, queued, may_idle, pid, hw_file).unwrap());
    /*TODO: fix crackling when using ring
    let _join_handle = match hw_file.openat("audio_shm", 0, 0) {
        Ok(shm_fd) => thread::spawn(move || uring_thread(inner_thread, pid, shm_fd).unwrap()),
        Err(_) => {
            println!("audiod: uring communication is not supported by the audio driver. falling back to standard IO");
            thread::spawn(move || scheme_thread(inner_thread, pid, hw_file).unwrap())
        }
    };
    */

    let mut readiness = ReadinessBased::new(Box::new(socket), 16);

    loop {
        readiness.read_and_process_requests(&mut scheme)?;
        readiness.poll_all_requests(&mut scheme)?;
        readiness.write_responses()?;
    }
}

fn main() {
    SchemeDaemon::new(inner);
}

fn inner(x: SchemeDaemon) -> ! {
    match daemon(x) {
        Ok(()) => {
            process::exit(0);
        }
        Err(err) => {
            eprintln!("audiod: {}", err);
            process::exit(1);
        }
    }
}
