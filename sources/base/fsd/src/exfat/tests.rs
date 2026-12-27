//! Host tests: volumes are made with `mkfs.exfat` and checked with
//! `fsck.exfat -n` after every scenario. They are skipped if exfatprogs is
//! not installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::*;
use crate::dev::BlockDev;

struct Image {
    path: PathBuf,
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Only succeeds once the last image of this process is gone.
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// A fresh volume of `mib` MiB, or None if mkfs.exfat is not available.
fn mkfs(name: &str, mib: u64, cluster: &str, label: Option<&str>) -> Option<Image> {
    let dir = std::env::temp_dir().join(format!("fsd-exfat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.img"));
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(mib << 20).unwrap();
    drop(file);
    let image = Image { path };
    let mut cmd = Command::new("mkfs.exfat");
    cmd.arg("-c").arg(cluster);
    if let Some(label) = label {
        cmd.arg("-L").arg(label);
    }
    let Ok(out) = cmd.arg(&image.path).output() else {
        eprintln!("mkfs.exfat not available, skipping");
        return None;
    };
    assert!(
        out.status.success(),
        "mkfs.exfat failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(image)
}

fn mount(path: &Path, read_only: bool) -> ExFat {
    let dev = Dev::new(BlockDev::open(path.to_str().unwrap(), read_only).unwrap());
    ExFat::new(dev, read_only).unwrap()
}

/// Runs `fsck.exfat -n` and fails on any complaint.
fn fsck(path: &Path) {
    let Ok(out) = Command::new("fsck.exfat").arg("-n").arg(path).output() else {
        eprintln!("fsck.exfat not available, skipping the check");
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let complaints: Vec<&str> = stdout
        .lines()
        .chain(stderr.lines())
        .filter(|l| !l.starts_with("exfatprogs version") && !l.contains(": clean. directories"))
        .collect();
    assert!(
        out.status.success() && complaints.is_empty(),
        "fsck.exfat ({}):\n{stdout}\n{stderr}",
        out.status
    );
}

fn boot_flags(path: &Path) -> u16 {
    let data = std::fs::read(path).unwrap();
    le16(&data, 106)
}

fn write_all(fs: &mut ExFat, path: &str, off: u64, data: &[u8]) {
    let mut done = 0;
    while done < data.len() {
        done += fs.write(path, off + done as u64, &data[done..]).unwrap();
    }
}

fn read_all(fs: &mut ExFat, path: &str) -> Vec<u8> {
    fs.open(path).unwrap();
    let size = fs.stat(path).unwrap().size as usize;
    let mut buf = vec![0xAA; size + 100];
    let mut n = 0;
    loop {
        // Odd-sized reads.
        let end = (n + 7777).min(buf.len());
        let r = fs.read(path, n as u64, &mut buf[n..end]).unwrap();
        if r == 0 {
            break;
        }
        n += r;
    }
    fs.close(path);
    assert_eq!(n, size, "{path}");
    buf.truncate(n);
    buf
}

fn put(fs: &mut ExFat, path: &str, data: &[u8]) {
    fs.create(path, false).unwrap();
    fs.open(path).unwrap();
    write_all(fs, path, 0, data);
    fs.close(path);
    fs.flush().unwrap();
}

fn names(fs: &mut ExFat, path: &str) -> Vec<String> {
    let mut v: Vec<String> = fs.list(path).unwrap().into_iter().map(|e| e.name).collect();
    v.sort();
    v
}

/// Deterministic pseudo-random numbers (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let seed = self.next();
        (0..n as u64)
            .map(|i| (seed.wrapping_add(i * 0x9E37) >> (i % 7)) as u8)
            .collect()
    }
}

fn errno<T: std::fmt::Debug>(r: Result<T>) -> i32 {
    r.unwrap_err().errno
}

#[test]
fn fresh_volume() {
    let Some(img) = mkfs("fresh", 32, "4K", Some("MyLabel")) else {
        return;
    };
    // A read-only mount changes nothing.
    let before = std::fs::read(&img.path).unwrap();
    let mut fs = mount(&img.path, true);
    assert!(fs.read_only());
    assert_eq!(fs.label().as_deref(), Some("MyLabel"));
    assert!(fs.list("").unwrap().is_empty());
    assert_eq!(fs.stat("").unwrap().kind, Kind::Dir);
    assert_eq!(errno(fs.stat("nothing")), ENOENT);
    assert_eq!(errno(fs.create("x", false)), EROFS);
    fs.shutdown();
    assert!(std::fs::read(&img.path).unwrap() == before);

    let mut fs = mount(&img.path, false);
    assert!(!fs.read_only());
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, VOLUME_DIRTY);
    let st = fs.statvfs().unwrap();
    assert_eq!(st.block_size, 4096);
    assert!(st.free > 0 && st.free < st.blocks);
    fs.shutdown();
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, 0);
    fsck(&img.path);

    // Without -L, and a label set with exfatlabel afterwards.
    let Some(img) = mkfs("fresh2", 32, "32K", None) else {
        return;
    };
    let mut fs = mount(&img.path, true);
    assert_eq!(fs.label(), None);
    fs.shutdown();
    if Command::new("exfatlabel")
        .arg(&img.path)
        .arg("Ünï Läbel")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let fs = mount(&img.path, true);
        assert_eq!(fs.label().as_deref(), Some("Ünï Läbel"));
    }
}

/// The fsck check itself must catch damage, or the other tests prove
/// nothing.
#[test]
fn fsck_catches_damage() {
    let Some(img) = mkfs("damage", 32, "4K", None) else {
        return;
    };
    if Command::new("fsck.exfat").arg("-V").output().is_err() {
        return;
    }
    let mut fs = mount(&img.path, false);
    put(&mut fs, "f", &[7; 10000]);
    // Free the file's clusters behind its back.
    let (d, slot) = fs.find_entry("f").unwrap();
    let mut chain = fs.chain_of(fs.node(d.id, slot).unwrap().alloc()).unwrap();
    fs.vol.shrink(&mut chain, 0).unwrap();
    fs.shutdown();
    let caught = std::panic::catch_unwind(|| fsck(&img.path));
    assert!(caught.is_err(), "fsck.exfat did not notice freed clusters");
}

#[test]
fn dirty_volume_stays_writable_and_dirty() {
    let Some(img) = mkfs("dirty", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    put(&mut fs, "f", b"data");
    // Gone without a clean shutdown.
    drop(fs);
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, VOLUME_DIRTY);
    let mut fs = mount(&img.path, false);
    assert!(!fs.read_only());
    assert_eq!(read_all(&mut fs, "f"), b"data");
    put(&mut fs, "g", b"more");
    fs.shutdown();
    // Still dirty: only fsck may clear it.
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, VOLUME_DIRTY);
    let mut fs = mount(&img.path, true);
    assert_eq!(read_all(&mut fs, "g"), b"more");
}

#[test]
fn damaged_main_boot_region_uses_backup_read_only() {
    let Some(img) = mkfs("backup", 32, "4K", Some("BK")) else {
        return;
    };
    let mut data = std::fs::read(&img.path).unwrap();
    data[100] ^= 0xFF; // VolumeSerialNumber, covered by the checksum
    std::fs::write(&img.path, &data).unwrap();
    let fs = mount(&img.path, false);
    assert!(fs.read_only());
    assert_eq!(fs.label().as_deref(), Some("BK"));
    // Both regions damaged: refuse.
    data[512 * 12 + 100] ^= 0xFF;
    std::fs::write(&img.path, &data).unwrap();
    let dev = Dev::new(BlockDev::open(img.path.to_str().unwrap(), true).unwrap());
    assert!(ExFat::new(dev, true).is_err());
}

/// Everything the FAT backend supports, on several cluster sizes.
#[test]
fn operations_on_all_cluster_sizes() {
    for cluster in ["512", "4K", "32K", "128K"] {
        let Some(img) = mkfs(&format!("ops-{cluster}"), 128, cluster, Some("OPS")) else {
            return;
        };
        operations(&img.path);
    }
}

fn operations(img: &Path) {
    let mut rng = Rng(0x1234_5678);
    let mut fs = mount(img, false);
    let cs = fs.vol.cs as usize;

    // Many files with long and Unicode names: the directory grows past
    // one cluster many times over.
    fs.create("many", true).unwrap();
    let mut expect = Vec::new();
    for i in 0..300 {
        let name = match i % 5 {
            0 => format!("file {i}.txt"),
            1 => format!("Ünïcödé-{i}-{}", "x".repeat(i % 120)),
            2 => format!("😀 emoji {i} 𝄞"),
            3 => format!("{i}-{}", "long".repeat(70))[..250].to_string(),
            _ => format!("ελληνικά Ω {i}"),
        };
        fs.create(&format!("many/{name}"), i % 7 == 0).unwrap();
        expect.push(name);
    }
    expect.sort();
    assert_eq!(names(&mut fs, "many"), expect);
    // A few with content.
    for (i, name) in expect.iter().enumerate().step_by(37) {
        if fs.stat(&format!("many/{name}")).unwrap().kind == Kind::File {
            let path = format!("many/{name}");
            fs.open(&path).unwrap();
            write_all(&mut fs, &path, 0, format!("content {i}").as_bytes());
            fs.close(&path);
        }
    }
    fs.shutdown();
    fsck(img);

    let mut fs = mount(img, false);
    assert_eq!(names(&mut fs, "many"), expect);
    // Case-insensitive lookups with the volume's up-case table.
    assert_eq!(fs.stat("MANY/ÜNÏCÖDÉ-1-X").unwrap().kind, Kind::File);
    assert_eq!(fs.stat("many/ΕΛΛΗΝΙΚΆ ω 4").unwrap().kind, Kind::File);
    assert_eq!(errno(fs.create("Many/FILE 0.TXT", false)), EEXIST);

    // Remove every other one, then refill: deleted slots get reused.
    for name in expect.iter().step_by(2) {
        let path = format!("many/{name}");
        let dir = fs.stat(&path).unwrap().kind == Kind::Dir;
        fs.remove(&path, dir).unwrap();
    }
    for i in 0..50 {
        fs.create(&format!("many/new {i}"), false).unwrap();
    }
    let mut left: Vec<String> = expect.iter().skip(1).step_by(2).cloned().collect();
    left.extend((0..50).map(|i| format!("new {i}")));
    left.sort();
    assert_eq!(names(&mut fs, "many"), left);
    fs.shutdown();
    fsck(img);

    // Big files written in odd chunk sizes.
    let mut fs = mount(img, false);
    fs.create("big", true).unwrap();
    let big = rng.bytes(3 * 1024 * 1024 + 12345);
    fs.create("big/a.bin", false).unwrap();
    fs.open("big/a.bin").unwrap();
    let mut off = 0;
    for chunk in big.chunks(4093) {
        assert_eq!(fs.write("big/a.bin", off, chunk).unwrap(), chunk.len());
        off += chunk.len() as u64;
    }
    fs.close("big/a.bin");
    assert_eq!(read_all(&mut fs, "big/a.bin"), big);

    // Overwrites at arbitrary offsets, and appends.
    let mut model = big.clone();
    fs.open("big/a.bin").unwrap();
    for _ in 0..40 {
        let off = rng.below(model.len() as u64 + 5000) as usize;
        let n = 1 + rng.below(3 * cs as u64) as usize;
        let data = rng.bytes(n);
        write_all(&mut fs, "big/a.bin", off as u64, &data);
        if off > model.len() {
            model.resize(off, 0);
        }
        let end = off + data.len();
        if end > model.len() {
            model.resize(end, 0);
        }
        model[off..end].copy_from_slice(&data);
    }
    fs.close("big/a.bin");
    assert_eq!(read_all(&mut fs, "big/a.bin"), model);

    // Sparse write far past the end: the gap reads as zeros.
    put(&mut fs, "big/sparse", b"head");
    fs.open("big/sparse").unwrap();
    write_all(&mut fs, "big/sparse", 1_000_000, b"tail");
    fs.close("big/sparse");
    let mut want = b"head".to_vec();
    want.resize(1_000_000, 0);
    want.extend_from_slice(b"tail");
    assert_eq!(read_all(&mut fs, "big/sparse"), want);

    // Truncate: shrink into the middle of a cluster, grow again (the old
    // bytes must not come back), and grow a file that was never written.
    fs.truncate("big/sparse", 3).unwrap();
    fs.truncate("big/sparse", 2 * cs as u64 + 77).unwrap();
    let mut want = b"hea".to_vec();
    want.resize(2 * cs + 77, 0);
    assert_eq!(read_all(&mut fs, "big/sparse"), want);
    fs.open("big/sparse").unwrap();
    write_all(&mut fs, "big/sparse", 10, b"x");
    fs.close("big/sparse");
    want[10] = b'x';
    assert_eq!(read_all(&mut fs, "big/sparse"), want);
    fs.create("big/empty", false).unwrap();
    fs.truncate("big/empty", 100_000).unwrap();
    assert_eq!(read_all(&mut fs, "big/empty"), vec![0; 100_000]);
    fs.truncate("big/empty", 0).unwrap();
    assert_eq!(fs.stat("big/empty").unwrap().size, 0);
    fs.truncate("big/a.bin", 1000).unwrap();
    model.truncate(1000);
    assert_eq!(read_all(&mut fs, "big/a.bin"), model);
    fs.shutdown();
    fsck(img);

    // Renames and moves.
    let mut fs = mount(img, false);
    fs.create("d1", true).unwrap();
    fs.create("d1/d2", true).unwrap();
    put(&mut fs, "d1/d2/f", b"moved file");
    fs.rename("d1/d2", "many/d2-moved", false).unwrap();
    assert_eq!(read_all(&mut fs, "many/d2-moved/f"), b"moved file");
    fs.rename("many/d2-moved/f", "top", false).unwrap();
    fs.rename("top", "TOP", false).unwrap();
    assert_eq!(
        names(&mut fs, "")
            .iter()
            .filter(|n| n.eq_ignore_ascii_case("top"))
            .count(),
        1
    );
    assert!(names(&mut fs, "").contains(&"TOP".to_string()));
    // Case-only rename of non-ASCII names: É and é are the same name.
    put(&mut fs, "É", b"accent");
    assert_eq!(errno(fs.create("é", false)), EEXIST);
    fs.rename("é", "é", false).unwrap();
    fs.rename("É", "é", false).unwrap();
    assert!(names(&mut fs, "").contains(&"é".to_string()));
    assert_eq!(read_all(&mut fs, "É"), b"accent");
    // Renames that grow and shrink the set.
    fs.rename("é", &"é".repeat(200), false).unwrap();
    fs.rename(&"É".repeat(200), "e2", false).unwrap();
    assert_eq!(read_all(&mut fs, "e2"), b"accent");
    // Replacing.
    put(&mut fs, "x", b"x");
    assert_eq!(errno(fs.rename("x", "Top", true)), EEXIST);
    fs.rename("x", "Top", false).unwrap();
    assert_eq!(read_all(&mut fs, "top"), b"x");
    assert_eq!(errno(fs.stat("x")), ENOENT);
    // Directory onto an empty directory, and onto a non-empty one.
    fs.create("empty", true).unwrap();
    fs.rename("d1", "empty", false).unwrap();
    assert_eq!(errno(fs.stat("d1")), ENOENT);
    assert_eq!(errno(fs.rename("empty", "many", false)), ENOTEMPTY);
    assert_eq!(errno(fs.rename("empty", "top", false)), ENOTDIR);
    assert_eq!(errno(fs.rename("top", "empty", false)), EISDIR);
    assert_eq!(errno(fs.rename("many", "many/inside", false)), EINVAL);
    assert_eq!(errno(fs.rename("nothing", "x", false)), ENOENT);
    assert_eq!(errno(fs.rename("top", "nodir/x", false)), ENOENT);
    assert_eq!(errno(fs.rename("top", "e2/x", false)), ENOTDIR);
    // Removing.
    assert_eq!(errno(fs.remove("many", true)), ENOTEMPTY);
    assert_eq!(errno(fs.remove("many", false)), EISDIR);
    assert_eq!(errno(fs.remove("top", true)), ENOTDIR);
    fs.open("top").unwrap();
    assert_eq!(errno(fs.remove("top", false)), EBUSY);
    assert_eq!(errno(fs.rename("top", "y", false)), EBUSY);
    fs.close("top");
    fs.remove("top", false).unwrap();
    fs.open("many/new 0").unwrap();
    assert_eq!(errno(fs.rename("many", "m2", false)), EBUSY);
    assert_eq!(errno(fs.remove("many/new 0", false)), EBUSY);
    fs.close("many/new 0");
    // Bad names.
    assert_eq!(errno(fs.create("a:b", false)), EINVAL);
    assert_eq!(errno(fs.create(&"n".repeat(256), false)), ENAMETOOLONG);
    fs.create(&"n".repeat(255), false).unwrap();
    fs.shutdown();
    fsck(img);

    // Everything is still there after mounting again.
    let mut fs = mount(img, false);
    assert_eq!(read_all(&mut fs, "big/a.bin"), model);
    assert_eq!(read_all(&mut fs, "e2"), b"accent");
    assert_eq!(fs.stat("empty/d2").unwrap_err().errno, ENOENT);
    assert_eq!(fs.stat("empty").unwrap().kind, Kind::Dir);
    let st = fs.statvfs().unwrap();
    fs.shutdown();
    fsck(img);
    // The boot sector's PercentInUse matches.
    let data = std::fs::read(img).unwrap();
    assert_eq!(
        u64::from(data[112]),
        (st.blocks - st.free) * 100 / st.blocks
    );
}

/// Interleaved writes fragment files; a NoFatChain file that cannot grow in
/// place must turn into a FAT chain.
#[test]
fn fragmentation() {
    for cluster in ["512", "4K"] {
        let Some(img) = mkfs(&format!("frag-{cluster}"), 32, cluster, None) else {
            return;
        };
        let mut rng = Rng(77);
        let mut fs = mount(&img.path, false);
        let cs = fs.vol.cs as usize;
        let mut files: Vec<(String, Vec<u8>)> =
            (0..6).map(|i| (format!("f{i}"), Vec::new())).collect();
        for (name, _) in &files {
            fs.create(name, false).unwrap();
            fs.open(name).unwrap();
        }
        for round in 0..60 {
            for (name, data) in files.iter_mut() {
                let n = cs / 2 + rng.below(cs as u64 * 2) as usize + round;
                let chunk = rng.bytes(n);
                write_all(&mut fs, name, data.len() as u64, &chunk);
                data.extend_from_slice(&chunk);
            }
        }
        for (name, _) in &files {
            fs.close(name);
        }
        let fragmented = |fs: &mut ExFat, name: &str| {
            let (d, slot) = fs.find_entry(name).unwrap();
            let node = fs.node(d.id, slot).unwrap();
            node.flags & NO_FAT_CHAIN == 0
        };
        assert!(files.iter().all(|(n, _)| fragmented(&mut fs, n)));
        // Delete some, then grow the others a lot.
        for (name, _) in files.iter().step_by(2) {
            fs.remove(name, false).unwrap();
        }
        files = files.into_iter().skip(1).step_by(2).collect();
        // A new file gets one contiguous run.
        put(&mut fs, "contig", &rng.bytes(5 * cs));
        assert!(!fragmented(&mut fs, "contig"));
        // Growing it past a neighbour converts it.
        put(&mut fs, "blocker", b"b");
        fs.open("contig").unwrap();
        let more = rng.bytes(3 * cs);
        write_all(&mut fs, "contig", 5 * cs as u64, &more);
        fs.close("contig");
        assert!(fragmented(&mut fs, "contig"));
        for (name, data) in files.iter_mut() {
            let extra = rng.bytes(20 * cs + 3);
            fs.open(name).unwrap();
            write_all(&mut fs, name, data.len() as u64, &extra);
            fs.close(name);
            data.extend_from_slice(&extra);
        }
        // Shrink a fragmented file into its first run, and grow it again.
        fs.truncate(&files[0].0, cs as u64 + 1).unwrap();
        files[0].1.truncate(cs + 1);
        fs.truncate(&files[0].0, 50 * cs as u64).unwrap();
        files[0].1.resize(50 * cs, 0);
        fs.shutdown();
        fsck(&img.path);

        let mut fs = mount(&img.path, false);
        for (name, data) in &files {
            assert!(read_all(&mut fs, name) == *data, "{name}");
        }
        assert_eq!(read_all(&mut fs, "contig").len(), 8 * cs);
        fs.shutdown();
        fsck(&img.path);
    }
}

/// Fill the volume to the last cluster, in files and directories.
#[test]
fn full_volume() {
    let Some(img) = mkfs("full", 16, "4K", None) else {
        return;
    };
    let mut rng = Rng(5);
    let mut fs = mount(&img.path, false);
    let mut files = Vec::new();
    let mut i = 0;
    'fill: loop {
        let name = format!("file-{i:04}-{}", "z".repeat(i % 40));
        if let Err(e) = fs.create(&name, false) {
            assert_eq!(e.errno, ENOSPC);
            break;
        }
        fs.open(&name).unwrap();
        let mut data = Vec::new();
        let target = 300_000 + rng.below(700_000) as usize;
        while data.len() < target {
            let chunk = rng.bytes(65_537);
            match fs.write(&name, data.len() as u64, &chunk) {
                Ok(n) => data.extend_from_slice(&chunk[..n]),
                Err(e) => {
                    assert_eq!(e.errno, ENOSPC);
                    fs.close(&name);
                    files.push((name, data));
                    break 'fill;
                }
            }
        }
        fs.close(&name);
        files.push((name, data));
        i += 1;
    }
    assert_eq!(fs.statvfs().unwrap().free, 0);
    // Nothing more fits, in any form.
    assert_eq!(errno(fs.truncate(&files[0].0, 10 << 20)), ENOSPC);
    let mut n = 0;
    while fs.create(&format!("empty{n}"), false).is_ok() {
        n += 1;
    }
    assert_eq!(errno(fs.create("dir", true)), ENOSPC);
    fs.shutdown();
    fsck(&img.path);

    let mut fs = mount(&img.path, false);
    for (name, data) in &files {
        assert!(read_all(&mut fs, name) == *data, "{name}");
    }
    // Free some space and use it again.
    for (name, _) in files.iter().step_by(3) {
        fs.remove(name, false).unwrap();
    }
    fs.create("dir", true).unwrap();
    put(&mut fs, "dir/after", &rng.bytes(500_000));
    fs.shutdown();
    fsck(&img.path);
}

/// Benign entries this driver does not know: kept, skipped, and the
/// clusters of a vendor allocation entry are freed with the file.
#[test]
fn unknown_benign_entries() {
    let Some(img) = mkfs("benign", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    put(&mut fs, "vendor", b"has a vendor extension");
    put(&mut fs, "alloc", b"has a vendor allocation");
    // Hand-made vendor allocation: one cluster.
    let mut chain = Chain::default();
    fs.vol.grow(&mut chain, 1).unwrap();
    let vcluster = chain.first();
    for (name, entry_type) in [("vendor", 0xE0u8), ("alloc", 0xE1)] {
        let (d, slot) = fs.find_entry(name).unwrap();
        let mut raw = fs.node(d.id, slot).unwrap().raw.clone();
        let mut e = [0u8; ENTRY];
        e[0] = entry_type;
        e[2..18].copy_from_slice(b"some vendor guid");
        if entry_type == 0xE1 {
            e[1] = ALLOC_POSSIBLE | NO_FAT_CHAIN;
            e[20..24].copy_from_slice(&vcluster.to_le_bytes());
            e[24..32].copy_from_slice(&fs.vol.cs.to_le_bytes());
        }
        raw.extend_from_slice(&e);
        raw[1] += 1;
        seal(&mut raw);
        // Put it where there is room for one more entry.
        fs.delete(d.id, slot).unwrap();
        let (d, slot) = fs.reserve(d, raw.len() / ENTRY).unwrap();
        fs.insert(d.id, slot, raw).unwrap();
    }
    fs.shutdown();
    fsck(&img.path);

    let mut fs = mount(&img.path, false);
    assert_eq!(read_all(&mut fs, "vendor"), b"has a vendor extension");
    fs.rename(
        "vendor",
        "renamed with a much longer name than before",
        false,
    )
    .unwrap();
    let (d, slot) = fs
        .find_entry("renamed with a much longer name than before")
        .unwrap();
    assert_eq!(
        fs.node(d.id, slot)
            .unwrap()
            .raw
            .chunks(ENTRY)
            .last()
            .unwrap()[0],
        0xE0
    );
    let free = fs.statvfs().unwrap().free;
    fs.remove("alloc", false).unwrap();
    // Its data cluster and the vendor cluster.
    assert_eq!(fs.statvfs().unwrap().free, free + 2);
    fs.shutdown();
    fsck(&img.path);
}

/// Timestamps are written as UTC with a valid zero offset, and other
/// offsets are honoured when reading.
#[test]
fn timestamps() {
    let Some(img) = mkfs("times", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    let before = now().0;
    put(&mut fs, "t", b"x");
    let st = fs.stat("t").unwrap();
    assert!(
        (st.mtime.0 - before).abs() <= 2,
        "{:?} vs {before}",
        st.mtime
    );
    let (d, slot) = fs.find_entry("t").unwrap();
    let raw = fs.node(d.id, slot).unwrap().raw.clone();
    assert_eq!(&raw[22..25], &[0x80, 0x80, 0x80]);
    // Pretend a camera in UTC+2 wrote it at the same local wall time.
    fs.update(d.id, slot, |raw| raw[23] = 0x80 | 8).unwrap();
    assert_eq!(fs.stat("t").unwrap().mtime.0, st.mtime.0 - 7200);
    fs.shutdown();
    fsck(&img.path);
}

/// Random operations checked against an in-memory model, with remounts and
/// fsck along the way.
#[test]
fn random_operations() {
    for (seed, cluster, mib) in [
        (1u64, "4K", 64u64),
        (2, "512", 32),
        (3, "32K", 64),
        (4, "4K", 8),
    ] {
        let Some(img) = mkfs(&format!("random-{seed}"), mib, cluster, None) else {
            return;
        };
        random_run(&img.path, seed, 1500, false);
    }
}

/// The same with the directory cache dropped before every operation, so
/// everything is read back from the device: the cache must never differ
/// from what was written.
#[test]
fn random_operations_without_cache() {
    for (seed, cluster, mib) in [(5u64, "512", 32u64), (6, "4K", 8)] {
        let Some(img) = mkfs(&format!("random-nc-{seed}"), mib, cluster, None) else {
            return;
        };
        random_run(&img.path, seed, 800, true);
    }
}

/// Up-casing the model uses; matches the volume's table for the names used.
fn upper(s: &str) -> String {
    s.chars()
        .map(|c| {
            let mut u = c.to_uppercase();
            match (u.next(), u.next()) {
                (Some(u), None) => u,
                _ => c,
            }
        })
        .collect()
}

#[derive(Clone, Debug)]
enum Item {
    Dir,
    File(Vec<u8>),
}

/// Paths by up-cased path, with their real name.
type Model = BTreeMap<String, (String, Item)>;

const NAMES: &[&str] = &[
    "a",
    "A",
    "file.txt",
    "FILE.TXT",
    "é",
    "É",
    "Ωmega",
    "ωMEGA",
    "😀",
    "😀 b",
    "жук",
    "ЖУК",
    "a name that is long enough to need several name entries",
    "x",
];

fn random_name(rng: &mut Rng) -> String {
    if rng.below(20) == 0 {
        // Up to 255 UTF-16 units.
        let n = 1 + rng.below(120) as usize;
        format!("long{}", "é😀".repeat(n / 3))
    } else {
        NAMES[rng.below(NAMES.len() as u64) as usize].to_string()
    }
}

fn children<'a>(
    model: &'a Model,
    dir: &str,
) -> impl Iterator<Item = (&'a String, &'a (String, Item))> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    model.iter().filter(move |(k, _)| {
        k.starts_with(&prefix) && !k[prefix.len()..].contains('/') && k.len() > prefix.len()
    })
}

fn verify(fs: &mut ExFat, model: &Model) {
    let mut dirs = vec![String::new()];
    while let Some(dir) = dirs.pop() {
        let real = if dir.is_empty() {
            String::new()
        } else {
            model[&dir].0.clone()
        };
        let mut want: Vec<String> = children(model, &dir)
            .map(|(_, (name, _))| name.rsplit('/').next().unwrap().to_string())
            .collect();
        want.sort();
        assert_eq!(names(fs, &real), want, "listing of {real:?}");
        for (k, (name, item)) in children(model, &dir) {
            match item {
                Item::Dir => {
                    assert_eq!(fs.stat(name).unwrap().kind, Kind::Dir);
                    dirs.push(k.clone());
                }
                Item::File(data) => assert!(read_all(fs, name) == *data, "contents of {name}"),
            }
        }
    }
}

fn random_run(img: &Path, seed: u64, ops: usize, no_cache: bool) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mount = |img: &Path, ro: bool| {
        let mut fs = mount(img, ro);
        if no_cache {
            fs.cache_limit = 0;
        }
        fs
    };
    let mut fs = mount(img, false);
    let mut model: Model = BTreeMap::new();
    let max_write = if fs.vol.boot.cluster_count < 4000 {
        400_000
    } else {
        70_000
    };
    // Outcomes per operation, to show the run covered what it should.
    let mut stats: BTreeMap<String, usize> = BTreeMap::new();
    let mut count = |what: &str, res: std::result::Result<(), i32>| {
        let key = match res {
            Ok(()) => format!("{what} ok"),
            Err(e) => format!("{what} {}", Error::new(e)),
        };
        *stats.entry(key).or_default() += 1;
    };
    for _ in 0..ops {
        let dirs: Vec<String> = std::iter::once(String::new())
            .chain(
                model
                    .iter()
                    .filter(|(_, v)| matches!(v.1, Item::Dir))
                    .map(|(k, _)| k.clone()),
            )
            .collect();
        let files: Vec<String> = model
            .iter()
            .filter(|(_, v)| matches!(v.1, Item::File(_)))
            .map(|(k, _)| k.clone())
            .collect();
        let entries: Vec<String> = model.keys().cloned().collect();
        let pick = |rng: &mut Rng, v: &[String]| v[rng.below(v.len() as u64) as usize].clone();
        let real = |model: &Model, k: &str| {
            if k.is_empty() {
                String::new()
            } else {
                model[k].0.clone()
            }
        };
        let join = |d: &str, n: &str| {
            if d.is_empty() {
                n.to_string()
            } else {
                format!("{d}/{n}")
            }
        };

        match rng.below(12) {
            0..=2 => {
                // Create a file or directory.
                let d = pick(&mut rng, &dirs);
                let name = random_name(&mut rng);
                let path = join(&real(&model, &d), &name);
                let key = upper(&path);
                let is_dir = rng.below(4) == 0;
                let res = fs.create(&path, is_dir);
                count(
                    if is_dir { "mkdir" } else { "create" },
                    res.as_ref().map(|_| ()).map_err(|e| e.errno),
                );
                match res {
                    Ok(()) => {
                        assert!(!model.contains_key(&key), "created {path} twice");
                        model.insert(
                            key,
                            (
                                path,
                                if is_dir {
                                    Item::Dir
                                } else {
                                    Item::File(Vec::new())
                                },
                            ),
                        );
                    }
                    Err(e) if e.errno == EEXIST => assert!(model.contains_key(&key), "{path}"),
                    Err(e) if e.errno == ENOSPC => {}
                    Err(e) => panic!("create {path}: {e}"),
                }
            }
            3..=5 if !files.is_empty() => {
                // Write somewhere, possibly past the end.
                let k = pick(&mut rng, &files);
                let path = model[&k].0.clone();
                let Item::File(data) = &mut model.get_mut(&k).unwrap().1 else {
                    unreachable!()
                };
                let off = rng.below(data.len() as u64 + 30_000) as usize;
                let n = rng.below(max_write) as usize + 1;
                let buf = rng.bytes(n);
                fs.open(&path).unwrap();
                let res = fs.write(&path, off as u64, &buf);
                count(
                    if off > data.len() {
                        "sparse write"
                    } else {
                        "write"
                    },
                    res.as_ref()
                        .map(|&n| if n < buf.len() { Err(-1) } else { Ok(()) })
                        .unwrap_or_else(|e| Err(e.errno)),
                );
                match res {
                    Ok(n) => {
                        assert!(n > 0);
                        if off > data.len() {
                            data.resize(off, 0);
                        }
                        if off + n > data.len() {
                            data.resize(off + n, 0);
                        }
                        data[off..off + n].copy_from_slice(&buf[..n]);
                    }
                    Err(e) if e.errno == ENOSPC => {}
                    Err(e) => panic!("write {path}: {e}"),
                }
                fs.close(&path);
            }
            6 if !files.is_empty() => {
                let k = pick(&mut rng, &files);
                let path = model[&k].0.clone();
                let Item::File(data) = &mut model.get_mut(&k).unwrap().1 else {
                    unreachable!()
                };
                let len = rng.below(data.len() as u64 * 2 + 10_000) as usize;
                let res = fs.truncate(&path, len as u64);
                count(
                    if len < data.len() { "shrink" } else { "grow" },
                    res.map_err(|e| e.errno),
                );
                match res {
                    Ok(()) => data.resize(len, 0),
                    Err(e) if e.errno == ENOSPC => {}
                    Err(e) => panic!("truncate {path}: {e}"),
                }
            }
            7 if !entries.is_empty() => {
                // Remove.
                let k = pick(&mut rng, &entries);
                let path = model[&k].0.clone();
                let is_dir = matches!(model[&k].1, Item::Dir);
                let res = fs.remove(&path, is_dir);
                count(
                    if is_dir { "rmdir" } else { "unlink" },
                    res.map_err(|e| e.errno),
                );
                if is_dir && children(&model, &k).next().is_some() {
                    assert_eq!(errno(res), ENOTEMPTY);
                } else {
                    res.unwrap();
                    model.remove(&k);
                }
                // The wrong kind is refused.
                assert_eq!(
                    errno(fs.remove(&path, !is_dir)),
                    if model.contains_key(&k) {
                        if is_dir {
                            EISDIR
                        } else {
                            ENOTDIR
                        }
                    } else {
                        ENOENT
                    }
                );
            }
            8..=9 if !entries.is_empty() => {
                // Rename, possibly replacing, possibly case-only.
                let k = pick(&mut rng, &entries);
                let from = model[&k].0.clone();
                let to = if rng.below(4) == 0 {
                    let (d, n) = split(&from);
                    join(
                        d,
                        &if n == n.to_lowercase() {
                            n.to_uppercase()
                        } else {
                            n.to_lowercase()
                        },
                    )
                } else {
                    let d = pick(&mut rng, &dirs);
                    join(&real(&model, &d), &random_name(&mut rng))
                };
                let kt = upper(&to);
                let noreplace = rng.below(4) == 0;
                let res = fs.rename(&from, &to, noreplace);
                count(
                    if upper(&from) == upper(&to) {
                        "case rename"
                    } else {
                        "rename"
                    },
                    res.map_err(|e| e.errno),
                );
                let src_dir = matches!(model[&k].1, Item::Dir);
                let expect = if kt.starts_with(&format!("{k}/")) {
                    Err(EINVAL)
                } else if kt == k {
                    Ok(())
                } else if let Some((_, dst)) = model.get(&kt) {
                    let dst_dir = matches!(dst, Item::Dir);
                    if noreplace {
                        Err(EEXIST)
                    } else if src_dir && !dst_dir {
                        Err(ENOTDIR)
                    } else if !src_dir && dst_dir {
                        Err(EISDIR)
                    } else if dst_dir && children(&model, &kt).next().is_some() {
                        Err(ENOTEMPTY)
                    } else {
                        Ok(())
                    }
                } else {
                    Ok(())
                };
                match (&res, expect) {
                    (Ok(()), Ok(())) => {
                        if kt == k {
                            if from != to {
                                model.get_mut(&k).unwrap().0 = to.clone();
                                // Children keep their names but the prefix changes.
                                let moved: Vec<String> = model
                                    .keys()
                                    .filter(|c| c.starts_with(&format!("{k}/")))
                                    .cloned()
                                    .collect();
                                for c in moved {
                                    let e = model.get_mut(&c).unwrap();
                                    e.0 = format!("{to}{}", &e.0[from.len()..]);
                                }
                            }
                        } else {
                            model.remove(&kt);
                            let moved: Vec<String> = model
                                .keys()
                                .filter(|c| **c == k || c.starts_with(&format!("{k}/")))
                                .cloned()
                                .collect();
                            for c in moved {
                                let (name, item) = model.remove(&c).unwrap();
                                let new_name = format!("{to}{}", &name[from.len()..]);
                                model.insert(upper(&new_name), (new_name, item));
                            }
                        }
                    }
                    (Err(e), Err(want)) => assert_eq!(e.errno, want, "rename {from} -> {to}"),
                    (Err(e), Ok(())) if e.errno == ENOSPC => {}
                    (res, want) => panic!("rename {from} -> {to}: {res:?}, expected {want:?}"),
                }
            }
            10 if !files.is_empty() => {
                // Read a random range.
                let k = pick(&mut rng, &files);
                let path = model[&k].0.clone();
                let Item::File(data) = &model[&k].1 else {
                    unreachable!()
                };
                let off = rng.below(data.len() as u64 + 100) as usize;
                let mut buf = vec![0xEE; rng.below(100_000) as usize];
                fs.open(&path).unwrap();
                let n = fs.read(&path, off as u64, &mut buf).unwrap();
                fs.close(&path);
                let want = &data[off.min(data.len())..(off + buf.len()).min(data.len())];
                assert_eq!(&buf[..n], want, "read {path} at {off}");
            }
            11 if rng.below(10) == 0 => {
                count("remount", Ok(()));
                fs.shutdown();
                fsck(img);
                fs = mount(img, false);
                verify(&mut fs, &model);
            }
            _ => {}
        }
    }
    fs.shutdown();
    fsck(img);
    let mut fs = mount(img, false);
    verify(&mut fs, &model);
    fs.shutdown();
    let files = model
        .values()
        .filter(|v| matches!(v.1, Item::File(_)))
        .count();
    eprintln!(
        "random run {seed}: {} entries ({files} files) at the end; {stats:#?}",
        model.len()
    );
}

/// DataLength and offsets past 4 GiB.
#[test]
fn large_file() {
    // Sparse: only the metadata is ever written.
    let Some(img) = mkfs("large", 5 << 10, "128K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    let len = (4 << 30) + 12345u64;
    put(&mut fs, "big", b"start");
    fs.truncate("big", len).unwrap();
    assert_eq!(fs.stat("big").unwrap().size, len);
    fs.open("big").unwrap();
    let mut buf = [0xAAu8; 100];
    assert_eq!(fs.read("big", len - 50, &mut buf).unwrap(), 50);
    assert!(buf[..50].iter().all(|&b| b == 0));
    assert_eq!(fs.read("big", 0, &mut buf[..5]).unwrap(), 5);
    assert_eq!(&buf[..5], b"start");
    assert_eq!(fs.read("big", len, &mut buf).unwrap(), 0);
    fs.close("big");
    fs.shutdown();
    fsck(&img.path);
    let mut fs = mount(&img.path, false);
    assert_eq!(fs.stat("big").unwrap().size, len);
    fs.truncate("big", (4 << 30) - 1).unwrap();
    fs.remove("big", false).unwrap();
    fs.shutdown();
    fsck(&img.path);
}

/// A directory without any clusters, as other implementations may leave
/// one, is listed as empty and gets a cluster when something is added.
#[test]
fn directory_without_clusters() {
    let Some(img) = mkfs("nocluster", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    for name in ["e", "e2"] {
        fs.create(name, true).unwrap();
        let (d, slot) = fs.find_entry(name).unwrap();
        let a = fs.node(d.id, slot).unwrap().alloc();
        let mut chain = fs.chain_of(a).unwrap();
        fs.vol.shrink(&mut chain, 0).unwrap();
        fs.update(d.id, slot, |raw| set_alloc(raw, Alloc::default()))
            .unwrap();
        fs.dirs.remove(&a.first);
    }
    assert!(fs.list("e").unwrap().is_empty());
    assert_eq!(fs.stat("e").unwrap().kind, Kind::Dir);
    assert_eq!(errno(fs.stat("e/x")), ENOENT);
    fs.remove("e2", true).unwrap();
    put(&mut fs, "e/f", b"inside");
    put(&mut fs, "g", b"moved in");
    fs.rename("g", "e/g", false).unwrap();
    assert_eq!(names(&mut fs, "e"), ["f", "g"]);
    assert_eq!(errno(fs.remove("e", true)), ENOTEMPTY);
    fs.shutdown();
    fsck(&img.path);
    let mut fs = mount(&img.path, false);
    assert_eq!(read_all(&mut fs, "e/g"), b"moved in");
    fs.remove("e/f", false).unwrap();
    fs.remove("e/g", false).unwrap();
    fs.remove("e", true).unwrap();
    fs.shutdown();
    fsck(&img.path);
}

/// A Volume GUID entry in the root is skipped and left alone.
#[test]
fn volume_guid_entry() {
    let Some(img) = mkfs("guid", 32, "512", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    let root = fs.root();
    fs.ensure(root).unwrap();
    let slot = fs.dir(root.id).unwrap().find_free(1).unwrap();
    let mut e = [0u8; ENTRY];
    e[0] = 0xA0;
    e[6..22].copy_from_slice(b"0123456789abcdef");
    seal(&mut e);
    let chain = fs.dir(root.id).unwrap().chain.clone();
    fs.vol
        .write_chain(&chain, (slot * ENTRY) as u64, &e)
        .unwrap();
    fs.shutdown();
    fsck(&img.path);

    let mut fs = mount(&img.path, false);
    assert!(fs.list("").unwrap().is_empty());
    for i in 0..100 {
        put(&mut fs, &format!("file number {i}"), b"x");
    }
    let chain = fs.dir(root.id).unwrap().chain.clone();
    let mut back = [0u8; ENTRY];
    fs.vol
        .read_chain(&chain, (slot * ENTRY) as u64, &mut back)
        .unwrap();
    assert_eq!(back, e);
    fs.shutdown();
    fsck(&img.path);
}

/// Rewrites the main boot region's checksum after changing sector 0.
fn patch_boot(path: &Path, f: impl FnOnce(&mut [u8])) {
    let mut data = std::fs::read(path).unwrap();
    f(&mut data[..512]);
    let sum = boot_checksum(&data, 512);
    for c in data[512 * 11..512 * 12].chunks_exact_mut(4) {
        c.copy_from_slice(&sum.to_le_bytes());
    }
    std::fs::write(path, &data).unwrap();
}

#[test]
fn unsupported_volumes_are_read_only() {
    type Patch = fn(&mut [u8]);
    let cases: [(&str, Patch); 4] = [
        ("texfat", |s| s[110] = 2),
        ("revision", |s| s[104] = 1),
        ("media-failure", |s| s[106] |= MEDIA_FAILURE as u8),
        ("reserved-flag", |s| s[107] |= 0x80),
    ];
    for (name, patch) in cases {
        let Some(img) = mkfs(name, 32, "4K", Some("RO")) else {
            return;
        };
        patch_boot(&img.path, patch);
        let mut fs = mount(&img.path, false);
        assert!(fs.read_only(), "{name}");
        assert_eq!(fs.label().as_deref(), Some("RO"));
        assert!(fs.list("").unwrap().is_empty());
        fs.shutdown();
    }
    // An allocation bitmap that does not mark the root directory as used
    // cannot be trusted for allocating.
    let Some(img) = mkfs("badbitmap", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, true);
    let boot = fs.vol.boot.clone();
    let bitmap = fs.vol.bitmap_chain().first();
    fs.shutdown();
    let heap = u64::from(boot.heap_offset) << boot.sector_shift;
    let pos = heap + u64::from(bitmap - 2) * boot.cluster_size();
    let bit = boot.root_cluster - 2;
    let mut data = std::fs::read(&img.path).unwrap();
    data[(pos + u64::from(bit / 8)) as usize] &= !(1 << (bit % 8));
    std::fs::write(&img.path, &data).unwrap();
    let fs = mount(&img.path, false);
    assert!(fs.read_only());
}

/// Byte position of entry `slot` of a cached directory.
fn entry_pos(fs: &ExFat, dir: u32, slot: usize) -> u64 {
    let chain = &fs.dir(dir).unwrap().chain;
    let off = (slot * ENTRY) as u64;
    let (c, _) = chain.find(off / fs.vol.cs).unwrap();
    let b = &fs.vol.boot;
    (u64::from(b.heap_offset) << b.sector_shift) + u64::from(c - 2) * fs.vol.cs + off % fs.vol.cs
}

/// A file whose clusters are not marked in the bitmap (a damaged volume
/// that still claims to be clean) may be read, but is not changed, and its
/// clusters are not handed to anyone else.
#[test]
fn clusters_missing_from_bitmap_are_not_reused() {
    let Some(img) = mkfs("crosslink", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    put(&mut fs, "a", &[b'A'; 4 * 4096]);
    let (d, slot) = fs.find_entry("a").unwrap();
    let first = fs.node(d.id, slot).unwrap().first;
    let bitmap = fs.vol.bitmap_chain().first();
    let b = fs.vol.boot.clone();
    fs.shutdown();
    let pos =
        (u64::from(b.heap_offset) << b.sector_shift) + u64::from(bitmap - 2) * b.cluster_size();
    let mut data = std::fs::read(&img.path).unwrap();
    for c in first..first + 4 {
        let bit = u64::from(c - 2);
        data[(pos + bit / 8) as usize] &= !(1 << (bit % 8));
    }
    std::fs::write(&img.path, &data).unwrap();

    let mut fs = mount(&img.path, false);
    assert!(!fs.read_only());
    // The first change finds the damage and stops all writing.
    assert_eq!(errno(fs.create("b", false)), EIO);
    assert!(fs.vol.poisoned);
    assert_eq!(errno(fs.create("b", false)), EROFS);
    assert_eq!(read_all(&mut fs, "a"), vec![b'A'; 4 * 4096]);
    fs.shutdown();
    // Left dirty for fsck, and the next mount still refuses to change it.
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, VOLUME_DIRTY);
    let mut fs = mount(&img.path, false);
    assert_eq!(errno(fs.create("b", false)), EIO);
    assert_eq!(read_all(&mut fs, "a"), vec![b'A'; 4 * 4096]);
    fs.shutdown();
    assert_eq!(boot_flags(&img.path) & VOLUME_DIRTY, VOLUME_DIRTY);

    // The per-file check alone: the allocation check passed, then the
    // bitmap lost the file's clusters behind our back.
    let Some(img) = mkfs("crosslink2", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    put(&mut fs, "a", &[b'A'; 4 * 4096]);
    let (d, slot) = fs.find_entry("a").unwrap();
    let a = fs.node(d.id, slot).unwrap().alloc();
    let mut chain = fs.chain_of(a).unwrap();
    fs.vol.shrink(&mut chain, 0).unwrap();
    fs.open("a").unwrap();
    assert_eq!(errno(fs.write("a", 0, b"x")), EIO);
    fs.close("a");
    assert_eq!(errno(fs.truncate("a", 0)), EIO);
    assert_eq!(errno(fs.remove("a", false)), EIO);
    assert_eq!(read_all(&mut fs, "a"), vec![b'A'; 4 * 4096]);
}

/// A benign primary entry whose SecondaryCount runs over the following
/// sets must not hide them.
#[test]
fn malformed_benign_primary() {
    let Some(img) = mkfs("benign-primary", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    fs.create("d", true).unwrap();
    let d = fs.find_dir("d").unwrap();
    let slot = fs.dir(d.id).unwrap().find_free(1).unwrap();
    let pos = entry_pos(&fs, d.id, slot);
    put(&mut fs, "d/x", b"x");
    fs.shutdown();
    let mut data = std::fs::read(&img.path).unwrap();
    // Move "x" one slot on so the bogus entry sits right in front of it.
    let x = data[pos as usize..pos as usize + 3 * ENTRY].to_vec();
    assert_eq!(x[0], 0x85);
    data[pos as usize + ENTRY..pos as usize + 4 * ENTRY].copy_from_slice(&x);
    data[pos as usize..pos as usize + ENTRY].fill(0);
    data[pos as usize] = 0xA5; // in-use, benign, primary
    data[pos as usize + 1] = 5;
    std::fs::write(&img.path, &data).unwrap();

    let mut fs = mount(&img.path, false);
    assert_eq!(names(&mut fs, "d"), ["x"]);
    assert_eq!(errno(fs.create("d/x", false)), EEXIST);
    assert_eq!(errno(fs.create("d/y", false)), EIO);
    fs.shutdown();
}

/// A directory whose own entry set has an unknown critical secondary entry
/// may be listed, but nothing in it may be opened or changed.
#[test]
fn unknown_critical_secondary_freezes_directory() {
    let Some(img) = mkfs("critical", 32, "512", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    fs.create("d", true).unwrap();
    put(&mut fs, "d/inside", b"data");
    let (p, slot) = fs.find_entry("d").unwrap();
    let mut raw = fs.node(p.id, slot).unwrap().raw.clone();
    let mut e = [0u8; ENTRY];
    e[0] = 0xC7; // in-use, critical, secondary, unknown
    raw.extend_from_slice(&e);
    raw[1] += 1;
    seal(&mut raw);
    fs.delete(p.id, slot).unwrap();
    let (p, slot) = fs.reserve(p, raw.len() / ENTRY).unwrap();
    // `insert` refuses to write sets it would not write itself.
    let pos = entry_pos(&fs, p.id, slot);
    fs.shutdown();
    let mut data = std::fs::read(&img.path).unwrap();
    data[pos as usize..pos as usize + raw.len()].copy_from_slice(&raw);
    std::fs::write(&img.path, &data).unwrap();

    let mut fs = mount(&img.path, false);
    assert_eq!(names(&mut fs, "d"), ["inside"]);
    assert_eq!(fs.stat("d/inside").unwrap().size, 4);
    assert_eq!(errno(fs.open("d/inside")), EIO);
    for i in 0..40 {
        assert_eq!(errno(fs.create(&format!("d/new {i}"), false)), EIO);
    }
    assert_eq!(errno(fs.remove("d/inside", false)), EIO);
    assert_eq!(errno(fs.rename("d", "e", false)), EIO);
    assert_eq!(errno(fs.remove("d", true)), ENOTEMPTY);
    fs.shutdown();
}

/// More than 18 secondary entries: a 255-unit name plus a vendor entry.
#[test]
fn long_sets() {
    let Some(img) = mkfs("longset", 32, "4K", None) else {
        return;
    };
    let mut fs = mount(&img.path, false);
    let name = "ü".repeat(255);
    put(&mut fs, &name, b"long");
    let (d, slot) = fs.find_entry(&name).unwrap();
    let mut raw = fs.node(d.id, slot).unwrap().raw.clone();
    let mut e = [0u8; ENTRY];
    e[0] = 0xE0;
    e[2..18].copy_from_slice(b"another vendor..");
    raw.extend_from_slice(&e);
    raw[1] += 1;
    assert_eq!(raw[1], 19);
    seal(&mut raw);
    fs.delete(d.id, slot).unwrap();
    let (d, slot) = fs.reserve(d, raw.len() / ENTRY).unwrap();
    fs.insert(d.id, slot, raw).unwrap();
    fs.shutdown();

    let mut fs = mount(&img.path, false);
    assert_eq!(read_all(&mut fs, &"Ü".repeat(255)), b"long");
    fs.rename(&name, &"v".repeat(255), false).unwrap();
    fs.create("other", false).unwrap();
    assert_eq!(read_all(&mut fs, &"V".repeat(255)), b"long");
    fs.shutdown();
    let mut fs = mount(&img.path, false);
    assert_eq!(read_all(&mut fs, &"v".repeat(255)), b"long");
    fs.shutdown();
    fsck(&img.path);
}
