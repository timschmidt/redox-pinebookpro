//! `ftw.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/ftw.h.html>.

use alloc::{boxed::Box, collections::BTreeSet, vec::Vec};
use core::mem::MaybeUninit;

use crate::{
    c_str::CStr,
    header::{
        dirent::{closedir, opendir, readdir},
        errno::{EINVAL, ENOENT},
        fcntl::{O_CLOEXEC, O_DIRECTORY, O_RDONLY},
        sys_stat::{S_IFDIR, S_IFLNK, S_IFMT, lstat, stat},
        unistd::{close, fchdir},
    },
    platform::{
        self, Pal, Sys,
        types::{c_char, c_int},
    },
};

/// File.
pub const FTW_F: c_int = 0;
/// Directory (before its contents).
pub const FTW_D: c_int = 1;
/// Directory that cannot be read.
pub const FTW_DNR: c_int = 2;
/// File whose status could not be got.
pub const FTW_NS: c_int = 3;
/// Symbolic link.
pub const FTW_SL: c_int = 4;
/// Directory, after its contents (`FTW_DEPTH`).
pub const FTW_DP: c_int = 5;
/// Symbolic link to a file that does not exist.
pub const FTW_SLN: c_int = 6;

/// Do not follow symbolic links.
pub const FTW_PHYS: c_int = 1;
/// Stay on the file system of the starting path.
pub const FTW_MOUNT: c_int = 2;
/// Work in each directory as its files are reported.
pub const FTW_CHDIR: c_int = 4;
/// Report a directory after its contents.
pub const FTW_DEPTH: c_int = 8;

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/ftw.h.html>.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FTW {
    /// Offset of the file's name in the path given.
    pub base: c_int,
    /// Depth below the starting path.
    pub level: c_int,
}

type NftwFn = unsafe extern "C" fn(*const c_char, *const stat, c_int, *mut FTW) -> c_int;
type FtwFn = unsafe extern "C" fn(*const c_char, *const stat, c_int) -> c_int;

enum Callback {
    Nftw(NftwFn),
    Ftw(FtwFn),
}

struct Walk {
    callback: Callback,
    flags: c_int,
    root_dev: u64,
    /// Directories walked (device, inode): when links are followed, one
    /// seen before is not walked again (as glibc), which also ends loops.
    visited: BTreeSet<(u64, u64)>,
    /// The path, NUL-terminated.
    path: Vec<u8>,
}

fn zeroed_stat() -> stat {
    unsafe { MaybeUninit::<stat>::zeroed().assume_init() }
}

/// Opens the directory `name` names (in the current directory with
/// FTW_CHDIR) for a later fchdir.
fn open_dir(name: *const c_char) -> Option<c_int> {
    let name = unsafe { CStr::from_ptr(name) };
    Sys::open(name, O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0).ok()
}

impl Walk {
    fn report(&mut self, st: &stat, kind: c_int, base: usize, level: c_int) -> c_int {
        let path = self.path.as_ptr().cast::<c_char>();
        match self.callback {
            Callback::Nftw(f) => {
                let mut ftw = FTW {
                    base: base as c_int,
                    level,
                };
                unsafe { f(path, st, kind, &mut ftw) }
            }
            Callback::Ftw(f) => unsafe { f(path, st, kind) },
        }
    }

    /// Walks the path in `self.path` (its name at `base`). The name used
    /// for system calls is the whole path, or with FTW_CHDIR (below the
    /// starting directory's parent) the name alone.
    fn walk(&mut self, base: usize, level: c_int) -> c_int {
        let chdir = self.flags & FTW_CHDIR != 0;
        let phys = self.flags & FTW_PHYS != 0;
        let name_at = if chdir && base < self.path.len() - 1 {
            base
        } else {
            0
        };
        let name = self.path[name_at..].as_ptr().cast::<c_char>();

        let mut st = zeroed_stat();
        let kind = if phys {
            if unsafe { lstat(name, &mut st) } < 0 {
                Some(FTW_NS)
            } else if st.st_mode & S_IFMT == S_IFLNK {
                Some(FTW_SL)
            } else {
                None
            }
        } else if unsafe { stat(name, &mut st) } < 0 {
            let errno = platform::ERRNO.get();
            if unsafe { lstat(name, &mut st) } == 0 && st.st_mode & S_IFMT == S_IFLNK {
                // ftw has no FTW_SLN: glibc reports such a link FTW_NS.
                Some(match self.callback {
                    Callback::Nftw(_) => FTW_SLN,
                    Callback::Ftw(_) => FTW_NS,
                })
            } else {
                if level == 0 {
                    platform::ERRNO.set(errno);
                    return -1;
                }
                st = zeroed_stat();
                Some(FTW_NS)
            }
        } else {
            None
        };
        if level == 0 {
            self.root_dev = st.st_dev as u64;
        } else if self.flags & FTW_MOUNT != 0 && kind != Some(FTW_NS) && st.st_dev as u64 != self.root_dev
        {
            return 0;
        }
        if let Some(kind) = kind {
            return self.report(&st, kind, base, level);
        }
        if st.st_mode & S_IFMT != S_IFDIR {
            return self.report(&st, FTW_F, base, level);
        }

        if !phys && !self.visited.insert((st.st_dev as u64, st.st_ino as u64)) {
            return 0;
        }

        // A directory: its entries are read in full first, so a walk holds
        // one directory open at a time whatever its depth.
        let dir = unsafe { opendir(name) };
        if dir.is_null() {
            return self.report(&st, FTW_DNR, base, level);
        }
        let mut entries: Vec<Vec<u8>> = Vec::new();
        loop {
            platform::ERRNO.set(0);
            let entry = readdir(unsafe { &mut *dir });
            if entry.is_null() {
                break;
            }
            let entry_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if entry_name != b"." && entry_name != b".." {
                entries.push(entry_name.to_vec());
            }
        }
        let read_errno = platform::ERRNO.get();
        closedir(unsafe { Box::from_raw(dir) });
        if read_errno != 0 {
            platform::ERRNO.set(read_errno);
            return -1;
        }

        if self.flags & FTW_DEPTH == 0 {
            let r = self.report(&st, FTW_D, base, level);
            if r != 0 {
                return r;
            }
        }

        let mut parent_fd = None;
        if chdir && !entries.is_empty() {
            let Some(here) = open_dir(c".".as_ptr()) else {
                return -1;
            };
            if Sys::chdir(unsafe { CStr::from_ptr(name) }).is_err() {
                let _ = close(here);
                return -1;
            }
            parent_fd = Some(here);
        }

        // The path without its NUL, and with a separator for the entries.
        let len = self.path.len() - 1;
        self.path.truncate(len);
        if !self.path.ends_with(b"/") {
            self.path.push(b'/');
        }
        let child_base = self.path.len();
        let mut result = 0;
        for entry in entries {
            self.path.truncate(child_base);
            self.path.extend_from_slice(&entry);
            self.path.push(0);
            result = self.walk(child_base, level + 1);
            if result != 0 {
                break;
            }
        }
        self.path.truncate(len);
        self.path.push(0);

        if let Some(fd) = parent_fd {
            let back = fchdir(fd);
            let _ = close(fd);
            if back < 0 && result == 0 {
                return -1;
            }
        }
        if result != 0 {
            return result;
        }
        if self.flags & FTW_DEPTH != 0 {
            return self.report(&st, FTW_DP, base, level);
        }
        0
    }
}

fn start(path: *const c_char, callback: Callback, flags: c_int) -> c_int {
    if path.is_null() {
        platform::ERRNO.set(EINVAL);
        return -1;
    }
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    if path.is_empty() {
        platform::ERRNO.set(ENOENT);
        return -1;
    }
    // Trailing separators are dropped (as glibc), "/" aside; the name
    // starts after the last separator.
    let path = match path.iter().rposition(|&b| b != b'/') {
        Some(end) => &path[..=end],
        None => &path[..1],
    };
    let base = if path == b"/" {
        0
    } else {
        path.iter().rposition(|&b| b == b'/').map_or(0, |slash| slash + 1)
    };

    let mut walk = Walk {
        callback,
        flags,
        root_dev: 0,
        visited: BTreeSet::new(),
        path: Vec::with_capacity(path.len() + 256),
    };
    walk.path.extend_from_slice(path);
    walk.path.push(0);

    // FTW_CHDIR: the starting path is reported from its parent directory.
    let mut origin = None;
    if flags & FTW_CHDIR != 0 {
        let Some(here) = open_dir(c".".as_ptr()) else {
            return -1;
        };
        if base > 0 {
            let mut parent = path[..base].to_vec();
            parent.push(0);
            if Sys::chdir(unsafe { CStr::from_ptr(parent.as_ptr().cast()) }).is_err() {
                let _ = close(here);
                return -1;
            }
        }
        origin = Some(here);
    }
    let result = walk.walk(base, 0);
    if let Some(fd) = origin {
        let errno = platform::ERRNO.get();
        let _ = fchdir(fd);
        let _ = close(fd);
        platform::ERRNO.set(errno);
    }
    result
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/nftw.html>.
///
/// Directories are read whole before their entries are walked, so the walk
/// keeps at most one directory open (and, with FTW_CHDIR, one descriptor
/// per level to come back with); `fd_limit` is not needed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nftw(
    path: *const c_char,
    func: Option<
        unsafe extern "C" fn(*const c_char, *const stat, c_int, *mut FTW) -> c_int,
    >,
    _fd_limit: c_int,
    flags: c_int,
) -> c_int {
    let Some(func) = func else {
        platform::ERRNO.set(EINVAL);
        return -1;
    };
    start(path, Callback::Nftw(func), flags)
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/ftw.html>.
#[deprecated]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ftw(
    path: *const c_char,
    func: Option<unsafe extern "C" fn(*const c_char, *const stat, c_int) -> c_int>,
    _ndirs: c_int,
) -> c_int {
    let Some(func) = func else {
        platform::ERRNO.set(EINVAL);
        return -1;
    };
    start(path, Callback::Ftw(func), 0)
}
