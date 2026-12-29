//! Read/replace files in an unmounted RedoxFS image, without FUSE or root.
use redoxfs::{BLOCK_SIZE, Disk, FileSystem, Node, Transaction, TreeData, TreePtr};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::FileExt,
    path::Path,
};
use syscall::{EINVAL, EIO, Error, Result};

struct Image {
    file: File,
    offset: u64,
    length: u64,
}
impl Image {
    fn position(&self, block: u64, length: usize) -> Result<u64> {
        let start = block.checked_mul(BLOCK_SIZE).ok_or(Error::new(EINVAL))?;
        if start
            .checked_add(length as u64)
            .filter(|&end| end <= self.length)
            .is_none()
        {
            return Err(Error::new(EINVAL));
        }
        self.offset.checked_add(start).ok_or(Error::new(EINVAL))
    }
}
impl Disk for Image {
    unsafe fn read_at(&mut self, block: u64, data: &mut [u8]) -> Result<usize> {
        let position = self.position(block, data.len())?;
        self.file
            .read_exact_at(data, position)
            .map_err(|_| Error::new(EIO))?;
        Ok(data.len())
    }
    unsafe fn write_at(&mut self, block: u64, data: &[u8]) -> Result<usize> {
        let position = self.position(block, data.len())?;
        self.file
            .write_all_at(data, position)
            .map_err(|_| Error::new(EIO))?;
        Ok(data.len())
    }
    fn size(&mut self) -> Result<u64> {
        Ok(self.length)
    }
}

fn find(tx: &mut Transaction<Image>, path: &str) -> Result<TreeData<Node>> {
    let mut parent = TreePtr::root();
    let mut found = None;
    for component in path.split('/').filter(|s| !s.is_empty()) {
        if component == "." || component == ".." {
            return Err(Error::new(EINVAL));
        }
        let node = tx.find_node(parent, component)?;
        parent = node.ptr();
        found = Some(node);
    }
    found.ok_or(Error::new(EINVAL))
}

fn create_exec(tx: &mut Transaction<Image>, path: &str) -> Result<TreeData<Node>> {
    let (parent, name) = path.rsplit_once('/').ok_or(Error::new(EINVAL))?;
    if name.is_empty() || name == "." || name == ".." {
        return Err(Error::new(EINVAL));
    }
    let parent = if parent.is_empty() {
        TreePtr::root()
    } else {
        find(tx, parent)?.ptr()
    };
    tx.create_node(parent, name, Node::MODE_FILE | 0o755, 0, 0)
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    let info = args.len() == 5 && args[3] == "info";
    if !info && args.len() != 6 {
        return Err(
            "usage: redoxfs-image IMAGE OFFSET_BYTES {info LENGTH_BYTES|get|put|create-exec REDOX_PATH HOST_PATH}"
                .into(),
        );
    }
    let offset: u64 = args[2].to_str().ok_or("invalid offset")?.parse()?;
    let operation = args[3].to_str().ok_or("invalid operation")?;
    if !info && !matches!(operation, "get" | "put" | "create-exec") {
        return Err("expected get, put or create-exec".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(!info && operation != "get")
        .open(&args[1])?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err("image must be a regular file".into());
    }
    let available = metadata
        .len()
        .checked_sub(offset)
        .ok_or("offset exceeds image size")?;
    let length = if info {
        args[4].to_str().ok_or("invalid partition size")?.parse()?
    } else {
        available
    };
    if offset % BLOCK_SIZE != 0 || length < BLOCK_SIZE || length > available {
        return Err("invalid partition offset".into());
    }
    let image = Image {
        file,
        offset,
        length,
    };
    let mut filesystem = FileSystem::open(image, None, Some(0), false)?;
    if info {
        if filesystem.header.size() > length {
            return Err("RedoxFS exceeds partition size".into());
        }
        println!("size={}", filesystem.header.size());
        println!(
            "uuid={:032x}",
            u128::from_be_bytes(filesystem.header.uuid())
        );
        return Ok(());
    }
    let path = args[4].to_str().ok_or("invalid path")?;
    if operation == "get" {
        let data = filesystem.tx(|tx| {
            let node = find(tx, path)?;
            let size = usize::try_from(node.data().size()).map_err(|_| Error::new(EINVAL))?;
            if size > 256 * 1024 * 1024 {
                return Err(Error::new(EINVAL));
            }
            let mut data = vec![0; size];
            if tx.read_node_inner(&node, 0, &mut data)? != size {
                return Err(Error::new(EIO));
            }
            Ok(data)
        })?;
        fs::write(Path::new(&args[5]), &data)?;
        println!("extracted {} bytes from {}", data.len(), path);
    } else {
        let data = fs::read(Path::new(&args[5]))?;
        filesystem.tx(|tx| {
            let node = if operation == "create-exec" {
                create_exec(tx, path)?
            } else {
                let node = find(tx, path)?;
                if !node.data().is_file() {
                    return Err(Error::new(EINVAL));
                }
                node
            };
            // Replace in one transaction; truncate so an older, longer file
            // cannot leave trailing data visible to the bootloader.
            tx.truncate_node(node.ptr(), 0, 0, 0)?;
            if tx.write_node(node.ptr(), 0, &data, 0, 0)? != data.len() {
                return Err(Error::new(EIO));
            }
            Ok(())
        })?;
        filesystem.disk.file.sync_all()?;
        println!("replaced {} with {} bytes", path, data.len());
    }
    Ok(())
}
