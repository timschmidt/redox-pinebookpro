use super::{F_EOF, FILE};
use crate::{
    c_str::{CStr, Kind, NulStr, Thin, WStr, Wide},
    header::{
        errno::EILSEQ,
        stdlib::MB_CUR_MAX,
        wchar::{get_char_encoded_length, mbrtowc},
    },
    io::Read,
    platform::{
        ERRNO,
        types::{c_char, wchar_t, wint_t},
    },
};
use core::{
    iter::Iterator,
    marker::PhantomData,
    ptr::{self},
};

pub struct BufferReader<'a, T: Kind> {
    buf: NulStr<'a, T>,
}

impl<'a> From<WStr<'a>> for BufferReader<'a, Wide> {
    fn from(buff: WStr<'a>) -> Self {
        BufferReader { buf: buff }
    }
}

impl<'a> From<CStr<'a>> for BufferReader<'a, Thin> {
    fn from(buff: CStr<'a>) -> Self {
        BufferReader { buf: buff }
    }
}

impl<'a, T: Kind> Iterator for BufferReader<'a, T> {
    type Item = Result<T::Char, i32>;

    fn next(&mut self) -> Option<Self::Item> {
        self.buf.split_first().map(|(c, r)| {
            self.buf = r;
            Ok(c)
        })
    }
}

/// The scanners read a character ahead: the one `next` returned last is
/// left unread, pushed back (as by ungetc) when the reader is dropped. (It
/// was left by seeking back, which a pipe or terminal can't.)
pub struct FileReader<'a, T: Kind> {
    f: &'a mut FILE,
    last: [u8; MB_CUR_MAX as usize],
    last_len: usize,
    phantom: PhantomData<T>,
}

impl<'a, T: Kind> Drop for FileReader<'a, T> {
    fn drop(&mut self) {
        for &b in self.last[..self.last_len].iter().rev() {
            self.f.unget.push(b);
        }
        if self.last_len > 0 {
            self.f.flags &= !F_EOF;
        }
    }
}

impl<'a, T: Kind> FileReader<'a, T> {
    // Gets the wchar at the current position
    #[inline]
    fn get_curret_char(&mut self) -> Result<Option<(T::Char, usize)>, i32> {
        if T::IS_THIN_NOT_WIDE {
            let mut buf: [u8; 1] = [0];
            match self.f.read(&mut buf) {
                Ok(0) => Ok(None),
                Ok(n) => {
                    self.last[0] = buf[0];
                    Ok(Some((T::Char::from(buf[0]), n)))
                }
                Err(_) => Err(-1),
            }
        } else {
            let buf = &mut [0; MB_CUR_MAX as usize];
            let mut encoded_length = 0;
            let mut bytes_read = 0;

            loop {
                match self.f.read(&mut buf[bytes_read..=bytes_read]) {
                    Ok(0) => return Ok(None),
                    Ok(_) => {}
                    Err(_) => return Err(-1),
                }

                bytes_read += 1;

                if bytes_read == 1 {
                    encoded_length = if let Some(el) = get_char_encoded_length(buf[0]) {
                        el
                    } else {
                        ERRNO.set(EILSEQ);
                        return Err(-1);
                    };
                }

                if bytes_read >= encoded_length {
                    break;
                }
            }

            self.last[..encoded_length].copy_from_slice(&buf[..encoded_length]);
            let mut wc: wchar_t = 0;
            let n = unsafe {
                mbrtowc(
                    &raw mut wc,
                    buf.as_ptr().cast::<c_char>(),
                    encoded_length,
                    ptr::null_mut(),
                )
            };
            if n == usize::MAX || n == usize::MAX - 1 {
                ERRNO.set(EILSEQ);
                return Err(-1);
            }

            Self::get_char_from_wint(wc as wint_t).map(|c| Some((c, encoded_length)))
        }
    }

    fn get_char_from_wint(wc: wint_t) -> Result<T::Char, i32> {
        T::char_from_u32(wc).ok_or(-1)
    }
}

impl<'a, T: Kind> Iterator for FileReader<'a, T> {
    type Item = Result<T::Char, i32>;

    fn next(&mut self) -> Option<Self::Item> {
        // The previous character is consumed now.
        self.last_len = 0;
        match self.get_curret_char() {
            Ok(Some((wc, encoded_length))) => {
                self.last_len = encoded_length;
                Some(Ok(wc))
            }
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        }
    }
}

impl<'a, T: Kind> From<&'a mut FILE> for FileReader<'a, T> {
    fn from(f: &'a mut FILE) -> Self {
        FileReader {
            f,
            last: [0; MB_CUR_MAX as usize],
            last_len: 0,
            phantom: PhantomData::<T>,
        }
    }
}

pub enum Reader<'a, T: Kind> {
    FILE(FileReader<'a, T>, PhantomData<T>),
    BUFFER(BufferReader<'a, T>),
}

impl<'a, T: Kind> Iterator for Reader<'a, T> {
    type Item = Result<T::Char, i32>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::FILE(r, _) => r.next(),
            Self::BUFFER(r) => r.next(),
        }
    }
}

impl<'a, T: Kind> From<&'a mut FILE> for Reader<'a, T> {
    fn from(f: &'a mut FILE) -> Self {
        Self::FILE(f.into(), PhantomData::<T>)
    }
}

impl<'a> From<WStr<'a>> for Reader<'a, Wide> {
    fn from(buff: WStr<'a>) -> Self {
        Self::BUFFER(buff.into())
    }
}

impl<'a> From<CStr<'a>> for Reader<'a, Thin> {
    fn from(buff: CStr<'a>) -> Self {
        Self::BUFFER(buff.into())
    }
}
