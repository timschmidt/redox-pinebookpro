//! Memory streams: `fmemopen()` and `open_memstream()`.
//!
//! The stream's `File` points at a [`MemFile`] instead of a descriptor;
//! `crate::fs::File` sends reads, writes and seeks here.

use alloc::boxed::Box;
use core::ptr;

use super::{FILE, constants::F_NORD, constants::F_NOWR, helpers};
use crate::{
    c_str::CStr,
    error::{Errno, ResultExtPtrMut},
    fs::File,
    header::{
        errno::{EILSEQ, EINVAL, ENOMEM, ENOSPC, EOVERFLOW},
        stdlib::{calloc, free, realloc},
        unistd::{SEEK_CUR, SEEK_END, SEEK_SET},
    },
    platform::types::{c_char, c_int, c_void, off_t, size_t, wchar_t},
};

enum Kind {
    /// `open_memstream()`: a growing `malloc()`ed buffer, published to the
    /// caller through these pointers.
    Dynamic {
        bufp: *mut *mut c_char,
        sizep: *mut size_t,
    },
    /// `open_wmemstream()`: as `Dynamic`, of wide characters. Wide output
    /// reaches the stream as UTF-8; `pending` keeps an unfinished sequence.
    /// Sizes and positions count wide characters.
    Wide {
        bufp: *mut *mut wchar_t,
        sizep: *mut size_t,
        pending: [u8; 4],
        pending_len: usize,
    },
    /// `fmemopen()`: a buffer of fixed size, freed at close if `owned`.
    /// Write-only streams keep the last byte for a terminating null.
    Fixed { owned: bool, keep_nul: bool },
}

pub struct MemFile {
    buf: *mut u8,
    /// Bytes `buf` holds.
    cap: usize,
    /// End of the data.
    len: usize,
    pos: usize,
    append: bool,
    readable: bool,
    writable: bool,
    kind: Kind,
}

impl MemFile {
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, Errno> {
        if !self.readable {
            return Err(Errno(crate::header::errno::EBADF));
        }
        let n = self.len.saturating_sub(self.pos).min(out.len());
        unsafe { ptr::copy_nonoverlapping(self.buf.add(self.pos), out.as_mut_ptr(), n) };
        self.pos += n;
        Ok(n)
    }

    pub fn write(&mut self, data: &[u8]) -> Result<usize, Errno> {
        if !self.writable {
            return Err(Errno(crate::header::errno::EBADF));
        }
        if self.append {
            self.pos = self.len;
        }
        if let Kind::Wide { .. } = self.kind {
            for &b in data {
                if let Some(c) = self.decode(b)? {
                    self.write_wide(c)?;
                }
            }
            self.publish();
            return Ok(data.len());
        }
        let n = match self.kind {
            Kind::Wide { .. } => unreachable!(),
            Kind::Dynamic { .. } => {
                let end = self.pos.checked_add(data.len()).ok_or(Errno(EOVERFLOW))?;
                // Room for the terminating null byte too.
                self.reserve(end + 1)?;
                if self.pos > self.len {
                    // Written past the end after a seek: the gap reads as 0.
                    unsafe { ptr::write_bytes(self.buf.add(self.len), 0, self.pos - self.len) };
                }
                data.len()
            }
            Kind::Fixed { keep_nul, .. } => {
                let limit = self.cap - usize::from(keep_nul);
                let n = limit.saturating_sub(self.pos).min(data.len());
                if n == 0 && !data.is_empty() {
                    return Err(Errno(ENOSPC));
                }
                n
            }
        };
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), self.buf.add(self.pos), n) };
        self.pos += n;
        if self.pos > self.len {
            self.len = self.pos;
            if self.len < self.cap {
                unsafe { *self.buf.add(self.len) = 0 };
            }
        }
        self.publish();
        Ok(n)
    }

    pub fn seek(&mut self, off: off_t, whence: c_int) -> Result<off_t, Errno> {
        let base = match whence {
            SEEK_SET => 0,
            SEEK_CUR => self.pos,
            SEEK_END => self.len,
            _ => return Err(Errno(EINVAL)),
        };
        let base = off_t::try_from(base).map_err(|_| Errno(EOVERFLOW))?;
        let new = base.checked_add(off).ok_or(Errno(EOVERFLOW))?;
        let new = usize::try_from(new).map_err(|_| Errno(EINVAL))?;
        if matches!(self.kind, Kind::Fixed { .. }) && new > self.cap {
            return Err(Errno(EINVAL));
        }
        self.pos = new;
        self.publish();
        off_t::try_from(new).map_err(|_| Errno(EOVERFLOW))
    }

    /// The next byte of wide output: the character it completes, if any.
    fn decode(&mut self, b: u8) -> Result<Option<u32>, Errno> {
        let Kind::Wide {
            ref mut pending,
            ref mut pending_len,
            ..
        } = self.kind
        else {
            unreachable!()
        };
        pending[*pending_len] = b;
        *pending_len += 1;
        let need = match pending[0] {
            0x00..=0x7F => 1,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 0,
        };
        if need == 0 || (*pending_len > 1 && b & 0xC0 != 0x80) {
            *pending_len = 0;
            return Err(Errno(EILSEQ));
        }
        if *pending_len < need {
            return Ok(None);
        }
        let sequence = &pending[..need];
        *pending_len = 0;
        match core::str::from_utf8(sequence) {
            Ok(s) => Ok(s.chars().next().map(u32::from)),
            Err(_) => Err(Errno(EILSEQ)),
        }
    }

    /// Writes one wide character at the position.
    fn write_wide(&mut self, c: u32) -> Result<(), Errno> {
        let end = self.pos.checked_add(2).ok_or(Errno(EOVERFLOW))?;
        // Room for the terminating null wide character too.
        self.reserve(end)?;
        let buf = self.buf.cast::<u32>();
        if self.pos > self.len {
            unsafe { ptr::write_bytes(buf.add(self.len), 0, self.pos - self.len) };
        }
        unsafe { *buf.add(self.pos) = c };
        self.pos += 1;
        if self.pos > self.len {
            self.len = self.pos;
            unsafe { *buf.add(self.len) = 0 };
        }
        Ok(())
    }

    /// Bytes of one element of the buffer.
    fn element_size(&self) -> usize {
        if let Kind::Wide { .. } = self.kind {
            size_of::<wchar_t>()
        } else {
            1
        }
    }

    fn reserve(&mut self, need: usize) -> Result<(), Errno> {
        if need <= self.cap {
            return Ok(());
        }
        let cap = need.max(self.cap.saturating_mul(2)).max(64);
        let bytes = cap
            .checked_mul(self.element_size())
            .ok_or(Errno(ENOMEM))?;
        let buf = unsafe { realloc(self.buf.cast(), bytes) }.cast::<u8>();
        if buf.is_null() {
            return Err(Errno(ENOMEM));
        }
        self.buf = buf;
        self.cap = cap;
        Ok(())
    }

    /// Tell an `open_memstream()` caller where the data is and how long it
    /// is: up to the position or the end, whichever comes first.
    fn publish(&mut self) {
        match self.kind {
            Kind::Dynamic { bufp, sizep } => unsafe {
                *bufp = self.buf.cast();
                *sizep = self.pos.min(self.len);
            },
            Kind::Wide { bufp, sizep, .. } => unsafe {
                *bufp = self.buf.cast();
                *sizep = self.pos.min(self.len);
            },
            Kind::Fixed { .. } => {}
        }
    }
}

impl Drop for MemFile {
    fn drop(&mut self) {
        match self.kind {
            Kind::Dynamic { .. } | Kind::Wide { .. } => self.publish(),
            Kind::Fixed { owned: true, .. } => unsafe { free(self.buf.cast()) },
            Kind::Fixed { owned: false, .. } => {}
        }
    }
}

fn mem_file(mem: MemFile, flags: c_int) -> *mut FILE {
    Box::into_raw(helpers::new_file(File::from_mem(Box::new(mem)), flags))
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fmemopen.html>.
///
/// # Safety
/// `buf`, if not null, must hold `size` bytes and outlive the stream;
/// `mode` must be a string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fmemopen(buf: *mut c_void, size: size_t, mode: *const c_char) -> *mut FILE {
    let mode = unsafe { CStr::from_ptr(mode) };
    (|| {
        let first = mode.first();
        if size == 0 || !matches!(first, b'r' | b'w' | b'a') {
            return Err(Errno(EINVAL));
        }
        let plus = mode.contains(b'+');
        let owned = buf.is_null();
        let buf = if owned {
            unsafe { calloc(size, 1) }.cast::<u8>()
        } else {
            buf.cast::<u8>()
        };
        if buf.is_null() {
            return Err(Errno(ENOMEM));
        }
        let len = match first {
            b'r' => size,
            b'w' => {
                unsafe { *buf = 0 };
                0
            }
            // Appending starts at the first null byte.
            _ => (0..size)
                .find(|&i| unsafe { *buf.add(i) } == 0)
                .unwrap_or(size),
        };
        let mem = MemFile {
            buf,
            cap: size,
            len,
            pos: if first == b'a' { len } else { 0 },
            append: first == b'a',
            readable: first == b'r' || plus,
            writable: first != b'r' || plus,
            kind: Kind::Fixed {
                owned,
                keep_nul: first != b'r' && !plus,
            },
        };
        let flags = if plus {
            0
        } else if first == b'r' {
            F_NOWR
        } else {
            F_NORD
        };
        Ok(mem_file(mem, flags))
    })()
    .or_errno_null_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/open_memstream.html>.
///
/// # Safety
/// `bufp` and `sizep` must stay valid until the stream is closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn open_memstream(bufp: *mut *mut c_char, sizep: *mut size_t) -> *mut FILE {
    (|| {
        if bufp.is_null() || sizep.is_null() {
            return Err(Errno(EINVAL));
        }
        let mut mem = MemFile {
            buf: ptr::null_mut(),
            cap: 0,
            len: 0,
            pos: 0,
            append: false,
            readable: false,
            writable: true,
            kind: Kind::Dynamic { bufp, sizep },
        };
        mem.reserve(1)?;
        unsafe { *mem.buf = 0 };
        mem.publish();
        Ok(mem_file(mem, F_NORD))
    })()
    .or_errno_null_mut()
}

/// `open_wmemstream()`, declared in `wchar.h`.
///
/// # Safety
/// `bufp` and `sizep` must stay valid until the stream is closed.
pub unsafe fn open_wmemstream(bufp: *mut *mut wchar_t, sizep: *mut size_t) -> *mut FILE {
    (|| {
        if bufp.is_null() || sizep.is_null() {
            return Err(Errno(EINVAL));
        }
        let mut mem = MemFile {
            buf: ptr::null_mut(),
            cap: 0,
            len: 0,
            pos: 0,
            append: false,
            readable: false,
            writable: true,
            kind: Kind::Wide {
                bufp,
                sizep,
                pending: [0; 4],
                pending_len: 0,
            },
        };
        mem.reserve(1)?;
        unsafe { *mem.buf.cast::<wchar_t>() = 0 };
        mem.publish();
        Ok(mem_file(mem, F_NORD))
    })()
    .or_errno_null_mut()
}
