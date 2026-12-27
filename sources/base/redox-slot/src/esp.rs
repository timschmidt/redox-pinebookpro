//! Files on the boot partition (FAT): the slot state and the bootloader's
//! extra environment.

use std::io::{self, Read, Seek, SeekFrom, Write};

use fatfs::{FileSystem, FsOptions};

use crate::part::Part;
use crate::state::{SlotState, SLOT_FILE_SIZE};

pub const SLOT_PATH: &str = "redox/slot";
pub const ENV_PATH: &str = "redox/env";

fn fat_err(err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("boot partition: {err}"))
}

pub struct Esp {
    fs: FileSystem<Part>,
}

impl Esp {
    pub fn open(part: Part) -> io::Result<Self> {
        let fs = FileSystem::new(part, FsOptions::new()).map_err(fat_err)?;
        Ok(Esp { fs })
    }

    pub fn read(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        match self.fs.root_dir().open_file(path) {
            Ok(mut f) => {
                let mut data = Vec::new();
                f.read_to_end(&mut data).map_err(fat_err)?;
                Ok(Some(data))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(fat_err(err)),
        }
    }

    /// Entries of directory `dir` ("" for the root): name, is a directory, size.
    pub fn list(&self, dir: &str) -> io::Result<Vec<(String, bool, u64)>> {
        let root = self.fs.root_dir();
        let d = if dir.is_empty() { root } else { root.open_dir(dir).map_err(fat_err)? };
        let mut out = Vec::new();
        for e in d.iter() {
            let e = e.map_err(fat_err)?;
            let name = e.file_name();
            if name != "." && name != ".." {
                out.push((name, e.is_dir(), e.len()));
            }
        }
        Ok(out)
    }

    /// Replace (or create) the file at `path`; its directory must exist.
    pub fn write(&self, path: &str, data: &[u8]) -> io::Result<()> {
        let mut f = self.fs.root_dir().create_file(path).map_err(fat_err)?;
        f.truncate().map_err(fat_err)?;
        f.write_all(data).map_err(fat_err)?;
        f.flush().map_err(fat_err)
    }

    pub fn slot_state(&self) -> io::Result<Option<SlotState>> {
        Ok(self.read(SLOT_PATH)?.and_then(|d| SlotState::parse(&d)))
    }

    /// Write the slot state: in place when the file exists with the fixed
    /// size (as the bootloader does), otherwise create it.
    pub fn store_slot_state(&self, state: &SlotState) -> io::Result<()> {
        let data = state.to_bytes();
        let root = self.fs.root_dir();
        // Both create calls open what already exists.
        root.create_dir("redox").map_err(fat_err)?;
        let mut f = root.create_file(SLOT_PATH).map_err(fat_err)?;
        f.seek(SeekFrom::Start(0)).map_err(fat_err)?;
        f.write_all(&data).map_err(fat_err)?;
        if f.seek(SeekFrom::End(0)).map_err(fat_err)? != SLOT_FILE_SIZE as u64 {
            f.seek(SeekFrom::Start(SLOT_FILE_SIZE as u64))
                .map_err(fat_err)?;
            f.truncate().map_err(fat_err)?;
        }
        f.flush().map_err(fat_err)
    }

    /// Remove `KEY=...` lines from the bootloader's extra environment.
    pub fn remove_env(&self, key: &str) -> io::Result<bool> {
        let Some(old) = self.read(ENV_PATH)? else {
            return Ok(false);
        };
        let text = String::from_utf8_lossy(&old);
        let prefix = format!("{key}=");
        let kept: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with(&prefix))
            .map(|l| format!("{l}\n"))
            .collect();
        if kept.len() == old.len() {
            return Ok(false);
        }
        let mut f = self
            .fs
            .root_dir()
            .open_file(ENV_PATH)
            .map_err(fat_err)?;
        f.write_all(kept.as_bytes()).map_err(fat_err)?;
        f.truncate().map_err(fat_err)?;
        f.flush().map_err(fat_err)?;
        Ok(true)
    }

    pub fn unmount(self) -> io::Result<()> {
        self.fs.unmount().map_err(fat_err)
    }
}
