//! On-disk structures of exFAT, as described by the Microsoft exFAT file
//! system specification: the boot sector, checksums, the up-case table,
//! timestamps and directory entry sets.

use syscall::error::{Error, Result, EINVAL, ENAMETOOLONG};

use crate::backend::{civil_from_days, days_from_civil};

/// Size of a directory entry.
pub const ENTRY: usize = 32;

pub const TYPE_BITMAP: u8 = 0x81;
pub const TYPE_UPCASE: u8 = 0x82;
pub const TYPE_LABEL: u8 = 0x83;
pub const TYPE_FILE: u8 = 0x85;
pub const TYPE_STREAM: u8 = 0xC0;
pub const TYPE_NAME: u8 = 0xC1;

/// EntryType bits.
pub const IN_USE: u8 = 0x80;
pub const SECONDARY: u8 = 0x40;
pub const BENIGN: u8 = 0x20;

pub const ATTR_READ_ONLY: u16 = 0x01;
pub const ATTR_DIR: u16 = 0x10;
pub const ATTR_ARCHIVE: u16 = 0x20;

/// GeneralSecondaryFlags bits.
pub const ALLOC_POSSIBLE: u8 = 0x01;
pub const NO_FAT_CHAIN: u8 = 0x02;

pub const FAT_EOC: u32 = 0xFFFF_FFFF;

/// VolumeFlags bits.
pub const ACTIVE_FAT: u16 = 0x01;
pub const VOLUME_DIRTY: u16 = 0x02;
pub const MEDIA_FAILURE: u16 = 0x04;
pub const CLEAR_TO_ZERO: u16 = 0x08;

pub const NAME_CHARS_PER_ENTRY: usize = 15;
pub const MAX_NAME: usize = 255;
/// Largest SecondaryCount of a primary entry (the File Name entries are
/// limited to 17 by the name length).
pub const MAX_SECONDARY: usize = 255;
pub const MAX_DIR_SIZE: u64 = 256 << 20;

/// Byte offsets of the fields of a file entry set that are rewritten.
const FILE_ATTR: usize = 4;
const STREAM: usize = ENTRY;
const STREAM_FLAGS: usize = STREAM + 1;
const STREAM_NAME_LEN: usize = STREAM + 3;
const STREAM_HASH: usize = STREAM + 4;
const STREAM_VALID: usize = STREAM + 8;
const STREAM_FIRST: usize = STREAM + 20;
const STREAM_SIZE: usize = STREAM + 24;

/// UtcOffset value meaning "valid, offset 0".
const UTC: u8 = 0x80;

pub fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// The fields of the boot sector that matter.
#[derive(Clone, Debug)]
pub struct Boot {
    pub volume_length: u64,
    pub fat_offset: u32,
    pub fat_length: u32,
    pub heap_offset: u32,
    pub cluster_count: u32,
    pub root_cluster: u32,
    pub revision: u16,
    pub flags: u16,
    /// log2 of the sector size.
    pub sector_shift: u32,
    /// log2 of the sectors per cluster.
    pub cluster_shift: u32,
    pub fats: u8,
    pub percent: u8,
}

impl Boot {
    /// Parses and sanity checks a boot sector.
    pub fn parse(s: &[u8]) -> std::result::Result<Self, String> {
        if &s[3..11] != b"EXFAT   " {
            return Err("not an exFAT boot sector".into());
        }
        if s[11..64].iter().any(|&b| b != 0) {
            return Err("MustBeZero field is not zero".into());
        }
        if s[510..512] != [0x55, 0xAA] {
            return Err("no boot signature".into());
        }
        let boot = Boot {
            volume_length: le64(s, 72),
            fat_offset: le32(s, 80),
            fat_length: le32(s, 84),
            heap_offset: le32(s, 88),
            cluster_count: le32(s, 92),
            root_cluster: le32(s, 96),
            revision: le16(s, 104),
            flags: le16(s, 106),
            sector_shift: u32::from(s[108]),
            cluster_shift: u32::from(s[109]),
            fats: s[110],
            percent: s[112],
        };
        let ss = boot.sector_shift;
        if !(9..=12).contains(&ss) {
            return Err(format!("bad BytesPerSectorShift {ss}"));
        }
        if boot.cluster_shift > 25 - ss {
            return Err(format!("bad SectorsPerClusterShift {}", boot.cluster_shift));
        }
        if boot.revision >> 8 != 1 {
            return Err(format!(
                "unsupported revision {}.{:02}",
                boot.revision >> 8,
                boot.revision & 0xFF
            ));
        }
        if boot.fats != 1 && boot.fats != 2 {
            return Err(format!("bad NumberOfFats {}", boot.fats));
        }
        let cc = u64::from(boot.cluster_count);
        if cc == 0 || cc > 0xFFFF_FFF5 {
            return Err(format!("bad ClusterCount {cc}"));
        }
        if boot.fat_offset < 24 || u64::from(boot.fat_length) << ss < (cc + 2) * 4 {
            return Err("bad FAT location".into());
        }
        let fats_end =
            u64::from(boot.fat_offset) + u64::from(boot.fat_length) * u64::from(boot.fats);
        if u64::from(boot.heap_offset) < fats_end {
            return Err("cluster heap overlaps the FAT".into());
        }
        if u64::from(boot.heap_offset) + (cc << boot.cluster_shift) > boot.volume_length {
            return Err("cluster heap extends past the volume".into());
        }
        if boot.root_cluster < 2 || u64::from(boot.root_cluster) > cc + 1 {
            return Err(format!("bad root directory cluster {}", boot.root_cluster));
        }
        Ok(boot)
    }

    pub fn cluster_size(&self) -> u64 {
        1 << (self.sector_shift + self.cluster_shift)
    }
}

/// Checksum of a boot region: the first 11 sectors, without VolumeFlags and
/// PercentInUse.
pub fn boot_checksum(region: &[u8], sector_size: usize) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in region[..sector_size * 11].iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u32::from(b));
    }
    sum
}

/// Whether sector 11 of a boot region holds the region's checksum.
pub fn boot_region_valid(region: &[u8], sector_size: usize) -> bool {
    let sum = boot_checksum(region, sector_size);
    region[sector_size * 11..sector_size * 12]
        .chunks_exact(4)
        .all(|c| u32::from_le_bytes(c.try_into().unwrap()) == sum)
}

pub fn table_checksum(raw: &[u8]) -> u32 {
    raw.iter().fold(0u32, |sum, &b| {
        sum.rotate_right(1).wrapping_add(u32::from(b))
    })
}

/// Checksum of a directory entry set, skipping its own SetChecksum field.
pub fn set_checksum(set: &[u8]) -> u16 {
    let mut sum = 0u16;
    for (i, &b) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u16::from(b));
    }
    sum
}

/// NameHash of an up-cased name.
pub fn name_hash(up: &[u16]) -> u16 {
    let mut hash = 0u16;
    for &c in up {
        hash = hash.rotate_right(1).wrapping_add(c & 0xFF);
        hash = hash.rotate_right(1).wrapping_add(c >> 8);
    }
    hash
}

/// The up-case table, expanded to all of the BMP.
pub struct Upcase {
    map: Vec<u16>,
}

impl Upcase {
    /// Expands a table as stored on disk, which may use the compression
    /// of the spec: 0xFFFF followed by the number of characters that map to
    /// themselves.
    pub fn from_table(raw: &[u8]) -> Self {
        let mut map: Vec<u16> = (0..=u16::MAX).collect();
        let mut i = 0usize;
        let mut skip = false;
        for c in raw.chunks_exact(2) {
            if i >= map.len() {
                break;
            }
            let v = u16::from_le_bytes([c[0], c[1]]);
            if skip {
                i += usize::from(v);
                skip = false;
            } else if v == 0xFFFF {
                skip = true;
            } else {
                map[i] = v;
                i += 1;
            }
        }
        // Path handling relies on '/' being itself and nothing else; no
        // sane table maps anything to or from it.
        let slash = u16::from(b'/');
        for (c, m) in map.iter_mut().enumerate() {
            if c == usize::from(slash) || *m == slash {
                *m = c as u16;
            }
        }
        Self { map }
    }

    /// A stand-in when the volume has no usable table.
    pub fn fallback() -> Self {
        let mut map: Vec<u16> = (0..=u16::MAX).collect();
        for (c, m) in map.iter_mut().enumerate() {
            let Some(ch) = char::from_u32(c as u32) else {
                continue;
            };
            let mut up = ch.to_uppercase();
            if let (Some(u), None) = (up.next(), up.next()) {
                if let Ok(u) = u16::try_from(u32::from(u)) {
                    *m = u;
                }
            }
        }
        Self { map }
    }

    pub fn upcase(&self, s: &[u16]) -> Vec<u16> {
        s.iter().map(|&c| self.map[usize::from(c)]).collect()
    }

    /// The up-cased UTF-16 form of a name or path, used to compare names.
    pub fn key(&self, s: &str) -> Vec<u16> {
        s.encode_utf16().map(|c| self.map[usize::from(c)]).collect()
    }
}

/// Checks a new file name and converts it to UTF-16.
pub fn encode_name(name: &str) -> Result<Vec<u16>> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(Error::new(EINVAL));
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > MAX_NAME {
        return Err(Error::new(ENAMETOOLONG));
    }
    if units
        .iter()
        .any(|&c| c < 0x20 || (c < 0x80 && b"\"*/:<>?\\|".contains(&(c as u8))))
    {
        return Err(Error::new(EINVAL));
    }
    Ok(units)
}

pub fn now() -> (i64, u32) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (now.as_secs() as i64, now.subsec_nanos())
}

/// A UTC time as a timestamp field and its 10 ms increment.
pub fn encode_time((secs, nanos): (i64, u32)) -> (u32, u8) {
    // The format covers 1980 to 2107.
    let min = days_from_civil(1980, 1, 1) * 86400;
    let max = days_from_civil(2107, 12, 31) * 86400 + 86399;
    let (secs, nanos) = if secs < min {
        (min, 0)
    } else if secs > max {
        (max, 999_999_999)
    } else {
        (secs, nanos)
    };
    let (y, m, d) = civil_from_days(secs.div_euclid(86400));
    let sod = secs.rem_euclid(86400) as u32;
    let ts = (((y - 1980) as u32) << 25)
        | (m << 21)
        | (d << 16)
        | ((sod / 3600) << 11)
        | ((sod / 60 % 60) << 5)
        | ((sod % 60) / 2);
    let inc = (sod % 2) * 100 + nanos / 10_000_000;
    (ts, inc as u8)
}

/// Seconds and nanoseconds since the epoch for a timestamp. The time is
/// taken as UTC unless the UtcOffset field says otherwise.
pub fn decode_time(ts: u32, inc: u8, utc_offset: u8) -> (i64, u32) {
    let year = i64::from(ts >> 25) + 1980;
    let month = i64::from((ts >> 21) & 0xF);
    let day = i64::from((ts >> 16) & 0x1F);
    if !(1..=12).contains(&month) || day == 0 {
        return (0, 0);
    }
    let hour = i64::from((ts >> 11) & 0x1F);
    let min = i64::from((ts >> 5) & 0x3F);
    let sec = i64::from(ts & 0x1F) * 2;
    let inc = inc.min(199);
    let mut secs = days_from_civil(year, month, day) * 86400
        + hour * 3600
        + min * 60
        + sec
        + i64::from(inc / 100);
    if utc_offset & 0x80 != 0 {
        // A signed 7-bit count of 15 minute steps; local = UTC + offset.
        let quarters = i64::from(((utc_offset << 1) as i8) >> 1);
        secs -= quarters * 15 * 60;
    }
    (secs, u32::from(inc % 100) * 10_000_000)
}

/// Number of directory entries in a file entry set for a name of `len`
/// UTF-16 units and `extra` other secondary entries.
pub fn set_len(len: usize, extra: usize) -> usize {
    2 + len.div_ceil(NAME_CHARS_PER_ENTRY) + extra
}

fn put_names(raw: &mut [u8], at: usize, name: &[u16]) {
    for (k, part) in name.chunks(NAME_CHARS_PER_ENTRY).enumerate() {
        let e = at + k * ENTRY;
        raw[e..e + ENTRY].fill(0);
        raw[e] = TYPE_NAME;
        for (j, &c) in part.iter().enumerate() {
            put16(raw, e + 2 + 2 * j, c);
        }
    }
}

/// A new File / Stream Extension / File Name entry set with all times set
/// to `now`.
pub fn new_set(name: &[u16], key: &[u16], attr: u16, alloc: Alloc, now: (i64, u32)) -> Vec<u8> {
    let count = set_len(name.len(), 0);
    let mut raw = vec![0u8; count * ENTRY];
    raw[0] = TYPE_FILE;
    raw[1] = (count - 1) as u8;
    put16(&mut raw, FILE_ATTR, attr);
    let (ts, inc) = encode_time(now);
    for o in [8, 12, 16] {
        put32(&mut raw, o, ts);
    }
    raw[20] = inc;
    raw[21] = inc;
    raw[22] = UTC;
    raw[23] = UTC;
    raw[24] = UTC;
    raw[STREAM] = TYPE_STREAM;
    raw[STREAM_NAME_LEN] = name.len() as u8;
    put16(&mut raw, STREAM_HASH, name_hash(key));
    set_alloc(&mut raw, alloc);
    put_names(&mut raw, 2 * ENTRY, name);
    seal(&mut raw);
    raw
}

/// A copy of the set `old` under a new name. Times, attributes, the
/// allocation and any further secondary entries are kept.
pub fn renamed_set(old: &[u8], names_end: usize, name: &[u16], key: &[u16]) -> Result<Vec<u8>> {
    let extra = &old[names_end..];
    let count = set_len(name.len(), extra.len() / ENTRY);
    if count - 1 > MAX_SECONDARY {
        return Err(Error::new(ENAMETOOLONG));
    }
    let mut raw = vec![0u8; count * ENTRY];
    raw[..2 * ENTRY].copy_from_slice(&old[..2 * ENTRY]);
    raw[1] = (count - 1) as u8;
    raw[STREAM_NAME_LEN] = name.len() as u8;
    put16(&mut raw, STREAM_HASH, name_hash(key));
    put_names(&mut raw, 2 * ENTRY, name);
    let names_end = (2 + name.len().div_ceil(NAME_CHARS_PER_ENTRY)) * ENTRY;
    raw[names_end..].copy_from_slice(extra);
    seal(&mut raw);
    Ok(raw)
}

/// Where a stream's data lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Alloc {
    pub first: u32,
    pub contig: bool,
    pub valid: u64,
    pub size: u64,
}

pub fn set_alloc(raw: &mut [u8], a: Alloc) {
    let mut flags = (raw[STREAM_FLAGS] & !NO_FAT_CHAIN) | ALLOC_POSSIBLE;
    if a.contig && a.first != 0 {
        flags |= NO_FAT_CHAIN;
    }
    raw[STREAM_FLAGS] = flags;
    put64(raw, STREAM_VALID, a.valid);
    put32(raw, STREAM_FIRST, a.first);
    put64(raw, STREAM_SIZE, a.size);
}

/// Sets the modification (and access) time and the archive attribute.
pub fn touch(raw: &mut [u8], now: (i64, u32)) {
    let (ts, inc) = encode_time(now);
    put32(raw, 12, ts);
    put32(raw, 16, ts);
    raw[21] = inc;
    raw[23] = UTC;
    raw[24] = UTC;
    let attr = le16(raw, FILE_ATTR) | ATTR_ARCHIVE;
    put16(raw, FILE_ATTR, attr);
}

/// Stores the set's checksum.
pub fn seal(raw: &mut [u8]) {
    let sum = set_checksum(raw);
    put16(raw, 2, sum);
}

/// A parsed File directory entry set.
#[derive(Clone, Debug)]
pub struct Node {
    /// Index of the File entry within its directory.
    pub slot: usize,
    /// The whole set as it is on disk.
    pub raw: Vec<u8>,
    pub name: String,
    /// Up-cased name.
    pub key: Vec<u16>,
    pub attr: u16,
    pub flags: u8,
    pub first: u32,
    pub valid: u64,
    pub size: u64,
    /// Offset in `raw` of the secondary entries after the name.
    pub names_end: usize,
    /// False if the set has critical secondary entries this code does not
    /// know, which must not be read or changed.
    pub known: bool,
    /// Whether the name can be used in a path.
    pub visible: bool,
    /// Allocations of benign secondary entries (vendor allocations).
    pub extra: Vec<Alloc>,
}

impl Node {
    pub fn parse(slot: usize, raw: Vec<u8>, up: &Upcase) -> std::result::Result<Self, String> {
        let count = raw.len() / ENTRY;
        if raw[0] != TYPE_FILE || usize::from(raw[1]) + 1 != count || count < 3 {
            return Err("malformed file entry".into());
        }
        if set_checksum(&raw) != le16(&raw, 2) {
            return Err("bad entry set checksum".into());
        }
        if raw[STREAM] != TYPE_STREAM {
            return Err("no stream extension entry".into());
        }
        let flags = raw[STREAM_FLAGS];
        let len = usize::from(raw[STREAM_NAME_LEN]);
        let valid = le64(&raw, STREAM_VALID);
        let first = le32(&raw, STREAM_FIRST);
        let size = le64(&raw, STREAM_SIZE);
        let name_entries = len.div_ceil(NAME_CHARS_PER_ENTRY);
        if len == 0 || 2 + name_entries > count {
            return Err("bad name length".into());
        }
        let mut name16 = Vec::with_capacity(len);
        for k in 0..name_entries {
            let e = (2 + k) * ENTRY;
            if raw[e] != TYPE_NAME {
                return Err("missing file name entry".into());
            }
            for j in 0..NAME_CHARS_PER_ENTRY {
                if name16.len() < len {
                    name16.push(le16(&raw, e + 2 + 2 * j));
                }
            }
        }
        let names_end = (2 + name_entries) * ENTRY;
        let mut known = true;
        let mut extra = Vec::new();
        for e in raw[names_end..].chunks_exact(ENTRY) {
            if e[0] & BENIGN == 0 {
                known = false;
            } else if e[1] & ALLOC_POSSIBLE != 0 {
                extra.push(Alloc {
                    first: le32(e, 20),
                    contig: e[1] & NO_FAT_CHAIN != 0,
                    valid: le64(e, 24),
                    size: le64(e, 24),
                });
            }
        }
        if valid > size {
            return Err("ValidDataLength beyond DataLength".into());
        }
        if flags & ALLOC_POSSIBLE == 0 && size != 0 {
            return Err("data without an allocation".into());
        }
        if size != 0 && first == 0 {
            return Err("data without a first cluster".into());
        }
        let key = up.upcase(&name16);
        if name_hash(&key) != le16(&raw, STREAM_HASH) {
            log::warn!(
                "exfat: name hash mismatch for {:?}",
                String::from_utf16_lossy(&name16)
            );
        }
        let (name, visible) = match String::from_utf16(&name16) {
            Ok(n) => {
                let ok = !n.contains(['/', '\0']) && n != "." && n != "..";
                (n, ok)
            }
            Err(_) => (String::from_utf16_lossy(&name16), false),
        };
        Ok(Self {
            slot,
            name,
            key,
            attr: le16(&raw, FILE_ATTR),
            flags,
            first,
            valid,
            size,
            names_end,
            known,
            visible,
            extra,
            raw,
        })
    }

    pub fn count(&self) -> usize {
        self.raw.len() / ENTRY
    }

    pub fn is_dir(&self) -> bool {
        self.attr & ATTR_DIR != 0
    }

    pub fn alloc(&self) -> Alloc {
        Alloc {
            first: if self.size == 0 { 0 } else { self.first },
            contig: self.flags & NO_FAT_CHAIN != 0,
            valid: self.valid,
            size: self.size,
        }
    }

    /// Created, modified and accessed times.
    pub fn times(&self) -> [(i64, u32); 3] {
        let r = &self.raw;
        [
            decode_time(le32(r, 8), r[20], r[22]),
            decode_time(le32(r, 12), r[21], r[23]),
            decode_time(le32(r, 16), 0, r[24]),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        // From the spec's example: hash of the up-cased name.
        let up = Upcase::fallback();
        let key = up.key("é");
        assert_eq!(key, vec![0xC9]);
        assert_eq!(name_hash(&[]), 0);
        // rotate_right(1) is the spec's ((x & 1) ? 0x8000 : 0) + (x >> 1).
        let mut h = 0u16;
        for b in [0x41u8, 0, 0x42, 0] {
            h = (if h & 1 != 0 { 0x8000 } else { 0 }) + (h >> 1) + u16::from(b);
        }
        assert_eq!(name_hash(&[0x41, 0x42]), h);
    }

    #[test]
    fn times() {
        let t = (
            days_from_civil(2024, 2, 29) * 86400 + 13 * 3600 + 7 * 60 + 9,
            120_000_000,
        );
        let (ts, inc) = encode_time(t);
        assert_eq!(decode_time(ts, inc, 0x80), t);
        assert_eq!(decode_time(ts, inc, 0), t);
        // Local time two hours ahead of UTC (+8 quarters).
        assert_eq!(decode_time(ts, inc, 0x80 | 8).0, t.0 - 7200);
        // Three hours behind (-12 quarters, 7-bit two's complement).
        assert_eq!(decode_time(ts, inc, 0x80 | (0x80 - 12)).0, t.0 + 3 * 3600);
        assert_eq!(decode_time(0, 0, 0), (0, 0));
    }

    #[test]
    fn upcase_compression() {
        // 'a'..'c' identity, then 'd' -> 'D'.
        let mut raw = Vec::new();
        for v in [0xFFFFu16, 100, u16::from(b'D')] {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let up = Upcase::from_table(&raw);
        assert_eq!(up.key("ad"), vec![u16::from(b'a'), u16::from(b'D')]);
        assert_eq!(up.key("e"), vec![u16::from(b'e')]);
    }

    #[test]
    fn sets_round_trip() {
        let up = Upcase::fallback();
        let name: Vec<u16> = "A rather long name, longer than fifteen.txt"
            .encode_utf16()
            .collect();
        let key = up.upcase(&name);
        let alloc = Alloc {
            first: 7,
            contig: true,
            valid: 10,
            size: 4096,
        };
        let raw = new_set(&name, &key, ATTR_ARCHIVE, alloc, now());
        let node = Node::parse(3, raw, &up).unwrap();
        assert_eq!(node.alloc(), alloc);
        assert_eq!(node.name, "A rather long name, longer than fifteen.txt");
        let short: Vec<u16> = "x".encode_utf16().collect();
        let raw = renamed_set(&node.raw, node.names_end, &short, &up.upcase(&short)).unwrap();
        let node2 = Node::parse(3, raw, &up).unwrap();
        assert_eq!(node2.name, "x");
        assert_eq!(node2.count(), 3);
        assert_eq!(node2.alloc(), alloc);
        assert_eq!(node2.times(), node.times());
    }
}
