//! Exercise real input scheme descriptor lifetimes in a disposable VM.
//! Event layout follows the pinned orbclient Event, KeyEvent and ButtonEvent.
//! This changes the active VT, so it is never included in a board image.
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

unsafe extern "C" {
    fn redox_fpath(fd: i32, out: *mut u8, len: usize) -> isize;
}

type Event = [u64; 3];
const KEY: u64 = 1;
const BUTTON: u64 = 3;
const DOWN: u64 = 1 << 8;
const SHIFT: u64 = 0x2a;
const CAPS: u64 = 0x3a;
const A: u64 = 0x1e;
const LEFT: u64 = 1;
const RIGHT: u64 = 4;

fn send(file: &mut File, fields: &[u64]) -> io::Result<()> {
    let bytes: Vec<_> = fields.iter().flat_map(|n| n.to_ne_bytes()).collect();
    assert_eq!(file.write(&bytes)?, bytes.len());
    Ok(())
}

fn activate(consumer: &File) -> io::Result<()> {
    let mut name = [0; 256];
    // SAFETY: the live descriptor and writable slice cover the entire call.
    let len = unsafe { redox_fpath(consumer.as_raw_fd(), name.as_mut_ptr(), name.len()) };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    let name = std::str::from_utf8(&name[..len as usize]).unwrap();
    let vt: u64 = name.rsplit('/').next().unwrap().parse().unwrap();
    assert!(vt > 1);
    send(&mut File::open("/scheme/input/control")?, &[1, vt])
}

fn expect(consumer: &mut File, expected: &[Event]) -> io::Result<()> {
    let mut bytes = [0; 24 * 16];
    let n = consumer.read(&mut bytes)?;
    assert_eq!(n % 24, 0);
    let events: Vec<Event> = bytes[..n]
        .chunks_exact(24)
        .map(|item| {
            std::array::from_fn(|i| u64::from_ne_bytes(item[8 * i..8 * i + 8].try_into().unwrap()))
        })
        .collect();
    assert_eq!(events, expected);
    Ok(())
}

fn main() -> io::Result<()> {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--qemu"));
    let mut consumer = File::open("/scheme/input/consumer")?;
    activate(&consumer)?;
    let producer = || File::open("/scheme/input/producer");
    let mut first = producer()?;
    let duplicate = first.try_clone()?;
    let mut second = producer()?;
    let mut typing = producer()?;
    let shift = [KEY, 0, DOWN | SHIFT];
    let a = [KEY, 0, DOWN | A];
    send(&mut first, &shift)?;
    drop(first);
    send(&mut typing, &a)?;
    send(&mut typing, &[KEY, 0, A])?;
    expect(&mut consumer, &[shift, [KEY, 65, DOWN | A], [KEY, 65, A]])?;
    drop(duplicate);
    send(&mut typing, &a)?;
    send(&mut typing, &[KEY, 0, A])?;
    expect(
        &mut consumer,
        &[[KEY, 0, SHIFT], [KEY, 97, DOWN | A], [KEY, 97, A]],
    )?;
    println!("PBP_INPUT_CLOSE");

    let mut first = producer()?;
    send(&mut first, &shift)?;
    send(&mut second, &shift)?;
    send(&mut first, &[BUTTON, LEFT, 0])?;
    send(&mut second, &[BUTTON, RIGHT, 0])?;
    drop(first);
    send(&mut typing, &a)?;
    expect(
        &mut consumer,
        &[
            shift,
            [BUTTON, LEFT, 0],
            [BUTTON, LEFT | RIGHT, 0],
            [BUTTON, RIGHT, 0],
            [KEY, 65, DOWN | A],
        ],
    )?;
    drop(second);
    drop(typing);
    expect(
        &mut consumer,
        &[[KEY, 0, SHIFT], [BUTTON, 0, 0], [KEY, 0, A]],
    )?;
    let lock = |file: &mut File| -> io::Result<u8> {
        let mut byte = [0];
        file.read_exact(&mut byte)?;
        Ok(byte[0])
    };
    let mut first = producer()?;
    assert_eq!(lock(&mut first)?, 0);
    send(&mut first, &[KEY, 0, DOWN | CAPS])?;
    send(&mut first, &[KEY, 0, CAPS])?;
    assert_eq!(lock(&mut first)?, 1);
    drop(first);
    let mut next = producer()?;
    assert_eq!(lock(&mut next)?, 1);
    send(&mut next, &a)?;
    send(&mut next, &[KEY, 0, A])?;
    send(&mut next, &[KEY, 0, DOWN | CAPS])?;
    send(&mut next, &[KEY, 0, CAPS])?;
    assert_eq!(lock(&mut next)?, 0);
    expect(
        &mut consumer,
        &[
            [KEY, 0, DOWN | CAPS],
            [KEY, 0, CAPS],
            [KEY, 65, DOWN | A],
            [KEY, 65, A],
            [KEY, 0, DOWN | CAPS],
            [KEY, 0, CAPS],
        ],
    )?;
    println!("PBP_INPUT_OK");
    Ok(())
}
