//! For a disposable QEMU virt image. Never issue a deep suspend request.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};

#[allow(dead_code)]
#[path = "../sources/base/drivers/common/src/resume.rs"]
mod resume;

const CONTROL: &str = "/scheme/sys/suspend_inhibit";
const EBUSY: i32 = 16;
const EINVAL: i32 = 22;

fn open(path: &str) -> File {
    OpenOptions::new().write(true).open(path).unwrap()
}

fn expect(mut f: &File, command: &[u8], errno: Option<i32>) {
    let result = f.write(command);
    match errno {
        None => assert_eq!(result.unwrap(), command.len()),
        Some(code) => assert_eq!(result.unwrap_err().raw_os_error(), Some(code)),
    }
}

fn blocked() {
    expect(&open("/scheme/sys/suspend"), b"park-test", Some(EBUSY));
    expect(&open("/scheme/sys/freeze"), b"timeout=1", Some(EBUSY));
}

fn main() -> io::Result<()> {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--qemu"));
    let counter = || fs::read_to_string("/scheme/sys/resume_count").unwrap();
    let before = counter();
    let lock = resume::SuspendLock::open()?;
    assert!(lock.supported());
    let guard = lock.hold()?;
    blocked();
    assert_eq!(lock.hold().err().unwrap().raw_os_error(), Some(EINVAL));
    drop(guard);
    let guard = lock.hold()?;
    drop(lock);
    blocked();
    drop(guard);
    let a = open(CONTROL);
    let b = open(CONTROL);
    for invalid in [&b"release"[..], b"hold\n", b"mem", &[b'x'; 300]] {
        expect(&a, invalid, Some(EINVAL));
    }
    expect(&a, b"hold", None);
    expect(&a, b"hold", Some(EINVAL));
    expect(&b, b"hold", None);
    blocked();
    expect(&a, b"release", None);
    expect(&a, b"release", Some(EINVAL));
    blocked();
    let copy = b.try_clone()?;
    drop(b);
    blocked();
    drop(copy);
    // Reuse the still-open first handle. Closing without release is
    // intentional. The host then requires two real park cycles.
    expect(&a, b"hold", None);
    blocked();
    drop(a);
    assert_eq!(before, counter());
    println!("PBP_INHIBIT_OK");
    Ok(())
}
