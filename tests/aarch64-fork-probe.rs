//! Reproduce a change in the parent's grant list between two reads by fork.
//! Run only on the disposable QEMU copy. All mappings are process-local.
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};

unsafe extern "C" {
    fn redox_cur_thrfd_v0() -> usize;
    fn redox_dup_v1(fd: usize, buf: *const u8, len: usize) -> usize;
    fn mmap(addr: usize, size: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> usize;
    fn munmap(addr: usize, size: usize) -> i32;
}

const PAGE: usize = 4096;
const START: usize = 0x20_0000_0000;
const N: usize = 48;
const PROT_READ: i32 = 4;
const MAP_FIXED_NOREPLACE: i32 = 12;
const MAP_SHARED: i32 = 1;

fn dup(fd: usize, path: &str) -> File {
    let result = unsafe { redox_dup_v1(fd, path.as_ptr(), path.len()) };
    assert!(
        result <= i32::MAX as usize,
        "dup {path} returned {}",
        result as isize
    );
    unsafe { File::from_raw_fd(result as i32) }
}

fn address(i: usize) -> usize {
    START + i * 2 * PAGE
}

fn map(file: &File, i: usize) {
    let addr = address(i);
    assert_eq!(
        unsafe {
            mmap(
                addr,
                PAGE,
                PROT_READ,
                MAP_SHARED | MAP_FIXED_NOREPLACE,
                file.as_raw_fd(),
                0,
            )
        },
        addr
    );
}

fn unmap(i: usize) {
    assert_eq!(unsafe { munmap(address(i), PAGE) }, 0);
}

fn scan(mut space: File, mut visit: impl FnMut(usize)) -> Vec<usize> {
    // GrantDesc on AArch64 contains four 64-bit words, starting with base.
    let mut records = [0u8; 16 * 32];
    let mut bases = Vec::new();
    loop {
        let n = space.read(&mut records).unwrap();
        if n == 0 {
            return bases;
        }
        assert_eq!(n % 32, 0);
        for record in records[..n].chunks_exact(32) {
            let base = usize::from_ne_bytes(record[..8].try_into().unwrap());
            if (START..address(N + 1)).contains(&base) {
                bases.push(base);
                visit(base);
            }
        }
    }
}

fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--qemu"));
    let source = File::open("/usr/bin/port-check-fork").unwrap();
    for i in 0..N {
        map(&source, i);
    }
    let thread = unsafe { redox_cur_thrfd_v0() };
    let parent = dup(thread, "addrspace");
    let fd = parent.as_raw_fd() as usize;
    let _child = dup(fd, "exclusive");
    let snapshot = scan(parent, |base| {
        if base == START {
            unmap(0);
            map(&source, N);
            // Fork resolves the file through the same handle after the read.
            let mut file = dup(fd, &format!("grant-fd-{START:016x}"));
            let mut header = [0; 4];
            file.read_exact(&mut header).unwrap();
            assert_eq!(&header, b"\x7fELF");
        }
    });
    assert_eq!(snapshot, (0..N).map(address).collect::<Vec<_>>());
    assert_eq!(
        scan(dup(thread, "addrspace"), |_| {}),
        (1..=N).map(address).collect::<Vec<_>>()
    );
    for i in 1..=N {
        unmap(i);
    }
    println!("PBP_FORK_OK");
}
