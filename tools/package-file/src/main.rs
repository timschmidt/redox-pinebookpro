//! Read one verified file without restoring a complete Cookbook stage.
use pkgar::PackageFile;
use pkgar::ext::{EntryExt, PackageSrcExt};
use pkgar_core::{Mode, PackageSrc};
use pkgar_keys::PublicKeyFile;
use redox_initfs::{InitFs, InodeKind};
use std::io::{Read, Write};
use std::path::Path;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn packaged(key: &Path, archive: &Path, path: &Path) -> Result<Vec<u8>> {
    let mut package = PackageFile::new(archive, &PublicKeyFile::open(key)?.pkey)?;
    let mut found = None;
    for entry in package.read_entries()? {
        if entry.check_path()? == path {
            if entry.mode()?.kind() != Mode::FILE || found.is_some() {
                return Err(format!("expected one regular file at {}", path.display()).into());
            }
            found = Some(entry);
        }
    }
    let entry =
        found.ok_or_else(|| format!("{} missing from {}", path.display(), archive.display()))?;
    let mut reader = package.data_reader(&entry)?;
    let mut data = Vec::new();
    reader.read_to_end(&mut data)?;
    entry.verify(blake3::hash(&data), data.len() as u64, &reader)?;
    reader.finish(&mut package)?;
    Ok(data)
}

/// Follow the two directory entries the bootstrap code actually uses.
/// A matching byte sequence somewhere else in the archive is insufficient.
fn server(bytes: &[u8]) -> Result<&[u8]> {
    let fs = InitFs::new(bytes, None)?;
    let mut inode = fs.root_inode();
    for name in [b"bin".as_slice(), b"redoxfs"] {
        let InodeKind::Dir(dir) = fs.get_inode(inode).ok_or("invalid directory")?.kind() else {
            return Err("missing initfs directory".into());
        };
        let mut found = None;
        for i in 0..dir.entry_count()? {
            let entry = dir.get_entry(i)?.ok_or("invalid initfs entry")?;
            if entry.name()? == name && found.replace(entry.inode()).is_some() {
                return Err("ambiguous initfs entry".into());
            }
        }
        inode = found.ok_or("missing /bin/redoxfs in initfs")?;
    }
    let node = fs.get_inode(inode).ok_or("invalid initfs file")?;
    if let InodeKind::File(file) = node.kind() {
        if node.mode() & 0o111 != 0 {
            return Ok(file.data()?);
        }
    }
    Err("expected executable /bin/redoxfs in initfs".into())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut out = std::io::stdout().lock();
    match args.as_slice() {
        [key, archive, path] => {
            out.write_all(&packaged(key.as_ref(), archive.as_ref(), path.as_ref())?)?
        }
        [image] => out.write_all(server(&std::fs::read(image)?)?)?,
        _ => return Err("expected PUBLIC_KEY PKGAR RELATIVE_PATH or INITFS".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pkgar_keys::SecretKeyFile;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[test]
    fn packaged_file_and_payload_integrity() -> Result<()> {
        let tmp = tempdir()?;
        let key = tmp.path().join("public");
        let secret = tmp.path().join("secret");
        let (public, private) = SecretKeyFile::new();
        public.save(&key)?;
        private.save(&secret)?;
        let archive = tmp.path().join("stage.pkgar");
        let tree = tmp.path().join("stage");
        let path = Path::new("usr/bin/redoxfs");
        fs::create_dir_all(tree.join("usr/bin"))?;
        fs::write(tree.join(path), b"sample server")?;
        pkgar::create(&secret, &archive, &tree)?;
        assert_eq!(packaged(&key, &archive, path)?, b"sample server");
        assert!(packaged(&key, &archive, Path::new("redoxfs")).is_err());
        let mut bytes = fs::read(&archive)?;
        let at = bytes
            .windows(13)
            .position(|b| b == b"sample server")
            .unwrap();
        bytes[at] ^= 1;
        fs::write(&archive, bytes)?;
        assert!(packaged(&key, &archive, path).is_err());
        Ok(())
    }

    #[test]
    fn initfs_requires_the_boot_servers_path_and_execute_permission() -> Result<()> {
        let tmp = tempdir()?;
        let source = tmp.path().join("tree");
        let bin = source.join("bin");
        fs::create_dir_all(&bin)?;
        let name = bin.join("redoxfs");
        let image = tmp.path().join("initfs.img");
        let make = || {
            redox_initfs_tools::archive(&redox_initfs_tools::Args {
                destination_path: &image,
                source: &source,
                bootstrap_code: &std::env::current_exe().unwrap(),
                max_size: 64 * 1024 * 1024,
            })
            .unwrap();
            fs::read(&image).unwrap()
        };
        fs::write(bin.join("other"), b"server")?;
        assert!(server(&make()).is_err());
        fs::write(&name, b"stale")?;
        fs::set_permissions(&name, fs::Permissions::from_mode(0o644))?;
        assert!(server(&make()).is_err());
        fs::set_permissions(&name, fs::Permissions::from_mode(0o755))?;
        let bytes = make();
        assert_eq!(server(&bytes)?, b"stale");
        assert!(server(&bytes[..24]).is_err());
        Ok(())
    }
}
