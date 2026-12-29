//! Copying files of the running system into another slot's file system
//! (user data and machine settings that an update should keep).

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use redoxfs::{Disk, FileSystem, Node, Transaction, TreePtr};
use syscall::{ENOENT, Error};

fn now() -> (u64, u32) {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs(), d.subsec_nanos())
}

fn io_err(path: &Path, err: std::io::Error) -> Error {
    eprintln!("redox-slot: {}: {err}", path.display());
    Error::new(syscall::EIO)
}

/// The directory at `components` below the root, created (mode 0755,
/// root-owned) where missing.
async fn dir_at<D: Disk>(tx: &mut Transaction<'_, D>, components: &[&str]) -> syscall::Result<TreePtr<Node>> {
    let mut ptr = TreePtr::root();
    for name in components {
        match tx.find_node(ptr, name).await {
            Ok(node) if node.data().is_dir() => ptr = node.ptr(),
            Ok(_) => return Err(Error::new(syscall::ENOTDIR)),
            Err(err) if err.errno == ENOENT => {
                let (s, ns) = now();
                let node = tx
                    .create_node(ptr, name, Node::MODE_DIR | 0o755, s, ns)
                    .await?;
                ptr = node.ptr();
                tx.sync_tree(node).await?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(ptr)
}

/// Copy `src` (file, symlink or directory tree) of the running system to
/// the same path in `tx`'s file system, replacing files that exist there
/// and merging into directories.
fn copy_tree<'a, 'b, D: Disk>(
    tx: &'a mut Transaction<'b, D>,
    parent: TreePtr<Node>,
    name: &'a str,
    src: &'a Path,
    skip: &'a [(u64, u64)],
    copied: &'a mut u64,
) -> std::pin::Pin<Box<dyn Future<Output = syscall::Result<()>> + 'a>>
where
    'b: 'a,
{
    Box::pin(async move {
        let meta = fs::symlink_metadata(src).map_err(|e| io_err(src, e))?;
        if skip.contains(&(meta.dev(), meta.ino())) {
            say!("redox-slot: not keeping {}", src.display());
            return Ok(());
        }
        let kind = if meta.is_dir() {
            Node::MODE_DIR
        } else if meta.file_type().is_symlink() {
            Node::MODE_SYMLINK
        } else if meta.is_file() {
            Node::MODE_FILE
        } else {
            // Sockets and the like: not worth keeping.
            return Ok(());
        };
        let mode = kind | (meta.permissions().mode() & 0o7777) as u16;

        let existing = match tx.find_node(parent, name).await {
            Ok(node) => Some(node),
            Err(err) if err.errno == ENOENT => None,
            Err(err) => return Err(err),
        };
        let node_ptr = match existing {
            Some(mut node) if kind == Node::MODE_DIR && node.data().is_dir() => {
                // The image's skeleton may have a more permissive mode or
                // a different owner than the user's existing directory.
                node.data_mut().set_mode(mode);
                node.data_mut().set_uid(meta.uid());
                node.data_mut().set_gid(meta.gid());
                let ptr = node.ptr();
                tx.sync_tree(node).await?;
                ptr
            }
            other => {
                if let Some(node) = other {
                    let old_type = node.data().mode() & Node::MODE_TYPE;
                    if let Err(err) = tx.remove_node(parent, name, old_type).await {
                        eprintln!("redox-slot: cannot replace {}: {err}", src.display());
                        return Err(err);
                    }
                }
                let mut node = tx
                    .create_node(parent, name, mode, meta.ctime() as u64, meta.ctime_nsec() as u32)
                    .await?;
                node.data_mut().set_uid(meta.uid());
                node.data_mut().set_gid(meta.gid());
                node.data_mut()
                    .set_mtime(meta.mtime() as u64, meta.mtime_nsec() as u32);
                let mut offset = 0;
                if kind == Node::MODE_SYMLINK {
                    let target = fs::read_link(src).map_err(|e| io_err(src, e))?;
                    let bytes = target.as_os_str().as_encoded_bytes();
                    tx.write_node_inner(&mut node, &mut offset, bytes).await?;
                } else if kind == Node::MODE_FILE {
                    let mut file = fs::File::open(src).map_err(|e| io_err(src, e))?;
                    let mut buf = vec![0; 1024 * 1024];
                    loop {
                        let n = file.read(&mut buf).map_err(|e| io_err(src, e))?;
                        if n == 0 {
                            break;
                        }
                        tx.write_node_inner(&mut node, &mut offset, &buf[..n]).await?;
                        // Keep the write cache small.
                        tx.sync(false).await?;
                    }
                    *copied += offset;
                }
                let ptr = node.ptr();
                tx.sync_tree(node).await?;
                ptr
            }
        };

        if kind == Node::MODE_DIR {
            let mut entries: Vec<_> = fs::read_dir(src)
                .map_err(|e| io_err(src, e))?
                .collect::<std::io::Result<_>>()
                .map_err(|e| io_err(src, e))?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let child = entry.file_name();
                let Some(child_name) = child.to_str() else {
                    eprintln!("redox-slot: cannot represent filename {:?}", entry.path());
                    return Err(Error::new(syscall::EILSEQ));
                };
                let path = entry.path();
                copy_tree(tx, node_ptr, child_name, &path, skip, copied).await?;
            }
        }
        Ok(())
    })
}

/// Copy each of `paths` (absolute) that exists below `root` (`/`: the
/// running system) to the same path in `fs`, except the files in `skip`
/// (such as the image being installed). Returns the bytes of file data
/// copied.
pub fn carry_over<D: Disk>(fs: &mut FileSystem<D>, root: &Path, paths: &[&str], skip: &[&Path]) -> syscall::Result<u64> {
    let skip: Vec<(u64, u64)> = skip
        .iter()
        .map(|p| fs::metadata(p).map(|m| (m.dev(), m.ino())).map_err(|e| io_err(p, e)))
        .collect::<syscall::Result<_>>()?;
    let mut copied = 0;
    pollster::block_on(fs.tx(async |tx| {
        for path in paths {
            let src = &root.join(path.trim_start_matches('/'));
            match fs::symlink_metadata(src) {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(io_err(src, err)),
            }
            let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
            let Some((name, dirs)) = components.split_last() else {
                continue;
            };
            let parent = dir_at(tx, dirs).await?;
            copy_tree(tx, parent, name, src, &skip, &mut copied).await?;
            say!("redox-slot: kept {path}");
        }
        Ok(())
    }))?;
    Ok(copied)
}

/// Paths inside a slot are resolved from its root, without following links.
fn components(dest: &str) -> syscall::Result<Vec<&str>> {
    let parts: Vec<_> = dest.split('/').filter(|c| !c.is_empty()).collect();
    if !dest.starts_with('/') || parts.is_empty() || parts.iter().any(|c| matches!(*c, "." | "..")) {
        return Err(Error::new(syscall::EINVAL));
    }
    Ok(parts)
}

/// Compare regular files without copying the slot's file to the running
/// filesystem. read_node_inner leaves the slot's access times unchanged.
pub fn compare<D: Disk>(fs: &mut FileSystem<D>, src: &Path, dest: &str) -> syscall::Result<bool> {
    let parts = components(dest)?;
    let meta = fs::symlink_metadata(src).map_err(|e| io_err(src, e))?;
    if !meta.is_file() {
        return Err(Error::new(syscall::EINVAL));
    }
    let mut file = fs::File::open(src).map_err(|e| io_err(src, e))?;
    pollster::block_on(fs.tx(async |tx| {
        let (name, dirs) = parts.split_last().ok_or(Error::new(syscall::EINVAL))?;
        let mut parent = TreePtr::root();
        for dir in dirs {
            let node = tx.find_node(parent, dir).await?;
            if !node.data().is_dir() {
                return Err(Error::new(syscall::ENOTDIR));
            }
            parent = node.ptr();
        }
        let node = tx.find_node(parent, name).await?;
        if !node.data().is_file() {
            return Err(Error::new(syscall::EINVAL));
        }
        if node.data().size() != meta.len() {
            return Ok(false);
        }
        let mut actual = vec![0; 128 * 1024];
        let mut expected = vec![0; actual.len()];
        let mut offset = 0;
        while offset < meta.len() {
            let n = tx.read_node_inner(&node, offset, &mut actual).await?;
            if n == 0 {
                return Err(Error::new(syscall::EIO));
            }
            file.read_exact(&mut expected[..n]).map_err(|e| io_err(src, e))?;
            if actual[..n] != expected[..n] {
                return Ok(false);
            }
            offset += n as u64;
        }
        Ok(file.read(&mut expected[..1]).map_err(|e| io_err(src, e))? == 0)
    }))
}

/// Copy the file (or tree) `src` of the running system to `dest` (absolute)
/// in `fs`, replacing what is there. Returns the bytes of file data copied.
pub fn put<D: Disk>(fs: &mut FileSystem<D>, src: &Path, dest: &str) -> syscall::Result<u64> {
    let components = components(dest)?;
    let Some((name, dirs)) = components.split_last() else {
        return Err(Error::new(syscall::EINVAL));
    };
    let mut copied = 0;
    pollster::block_on(fs.tx(async |tx| {
        let parent = dir_at(tx, dirs).await?;
        copy_tree(tx, parent, name, src, &[], &mut copied).await
    }))?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn comparison_reads_all_records_without_changing_the_slot() {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let disk = redoxfs::DiskMemory::new(16 << 20);
                let mut fs = pollster::block_on(FileSystem::create(disk, None, 1, 0)).unwrap();
                let root = std::env::temp_dir().join(format!("slot-compare-{}-{}", std::process::id(), now().1));
                fs::create_dir(&root).unwrap();
                let src = root.join("file");
                let dest = "/usr/lib/boot/kernel";
                let mut data = vec![7; 1024 * 1024 + 11];
                fs::write(&src, &data).unwrap();
                for bad in ["", "/", "relative", "/../file", "/usr/./file"] {
                    assert!(put(&mut fs, &src, bad).is_err());
                    assert!(compare(&mut fs, &src, bad).is_err());
                }
                assert_eq!(put(&mut fs, &src, dest).unwrap(), data.len() as u64);
                let generation = fs.header.generation();
                assert!(compare(&mut fs, &src, dest).unwrap());
                *data.last_mut().unwrap() = 6;
                fs::write(&src, &data).unwrap();
                assert!(!compare(&mut fs, &src, dest).unwrap());
                fs::write(&src, b"").unwrap();
                assert!(!compare(&mut fs, &src, dest).unwrap());
                assert!(compare(&mut fs, &src, "/usr/lib").is_err());
                assert!(compare(&mut fs, &src, "/missing/file").is_err());
                assert!(compare(&mut fs, &root, dest).is_err());
                assert_eq!(fs.header.generation(), generation);
                put(&mut fs, &src, dest).unwrap();
                assert!(compare(&mut fs, &src, dest).unwrap());
                let link = root.join("link");
                std::os::unix::fs::symlink("file", &link).unwrap();
                put(&mut fs, &link, "/link").unwrap();
                assert!(compare(&mut fs, &src, "/link").is_err());
                assert!(compare(&mut fs, &link, dest).is_err());
                fs::remove_dir_all(root).unwrap();
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn user_files_must_be_kept_or_fail_the_install() {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let disk = redoxfs::DiskMemory::new(8 << 20);
                let mut fs = pollster::block_on(FileSystem::create(disk, None, 1, 0)).unwrap();
                let root = std::env::temp_dir().join(format!("slot-keep-{}-{}", std::process::id(), now().1));
                fs::create_dir(&root).unwrap();
                let home = root.join("home");
                fs::create_dir(&home).unwrap();
                fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
                let data = home.join("data");
                let image = home.join("image");
                fs::write(&data, b"hello").unwrap();
                fs::write(&image, b"skip me").unwrap();
                let paths = &["/missing", "/home"];
                assert_eq!(carry_over(&mut fs, &root, paths, &[&image]).unwrap(), 5);

                // Merging into an existing directory must preserve private modes.
                fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
                assert_eq!(carry_over(&mut fs, &root, paths, &[&image]).unwrap(), 5);
                pollster::block_on(fs.tx(async |tx| {
                    let dir = tx.find_node(TreePtr::root(), "home").await?;
                    assert_eq!(dir.data().mode(), Node::MODE_DIR | 0o700);
                    assert!(tx.find_node(dir.ptr(), "image").await.is_err());
                    Ok(())
                })).unwrap();

                // Errors other than ENOENT and unrepresentable names are fatal.
                assert!(carry_over(&mut fs, &root, &["/home/data/error"], &[]).is_err());
                let bad = home.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
                fs::write(&bad, b"data").unwrap();
                assert!(carry_over(&mut fs, &root, paths, &[]).is_err());
                fs::remove_file(&bad).unwrap();

                // Never silently skip a file that collides with a nonempty tree.
                fs::remove_file(&image).unwrap();
                fs::remove_file(&data).unwrap();
                fs::remove_dir(&home).unwrap();
                fs::write(&home, b"collides").unwrap();
                assert!(carry_over(&mut fs, &root, paths, &[]).is_err());
                fs::remove_file(&home).unwrap();
                fs::remove_dir(&root).unwrap();
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
