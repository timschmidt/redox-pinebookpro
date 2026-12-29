//! GUID partition table: reading, and rewriting both copies.

use std::io::{self, Read, Seek, SeekFrom, Write};

pub const SECTOR: u64 = 512;
pub const MIB_SECTORS: u64 = (1 << 20) / SECTOR;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
    pub name: String,
}

impl Entry {
    pub fn is_used(&self) -> bool {
        self.type_guid != [0; 16]
    }

    pub fn sectors(&self) -> u64 {
        self.last_lba - self.first_lba + 1
    }

    pub fn start_bytes(&self) -> u64 {
        self.first_lba * SECTOR
    }

    pub fn len_bytes(&self) -> u64 {
        self.sectors() * SECTOR
    }

    fn parse(b: &[u8]) -> Self {
        let name: Vec<u16> = b[56..128]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        Entry {
            type_guid: b[0..16].try_into().unwrap(),
            unique_guid: b[16..32].try_into().unwrap(),
            first_lba: le64(&b[32..]),
            last_lba: le64(&b[40..]),
            attributes: le64(&b[48..]),
            name: String::from_utf16_lossy(&name),
        }
    }

    fn write(&self, b: &mut [u8]) {
        b.fill(0);
        if !self.is_used() {
            return;
        }
        b[0..16].copy_from_slice(&self.type_guid);
        b[16..32].copy_from_slice(&self.unique_guid);
        b[32..40].copy_from_slice(&self.first_lba.to_le_bytes());
        b[40..48].copy_from_slice(&self.last_lba.to_le_bytes());
        b[48..56].copy_from_slice(&self.attributes.to_le_bytes());
        for (i, c) in self.name.encode_utf16().take(36).enumerate() {
            b[56 + 2 * i..58 + 2 * i].copy_from_slice(&c.to_le_bytes());
        }
    }
}

#[derive(Clone, Debug)]
pub struct Gpt {
    /// Primary header (one sector) as read; fields are patched on write.
    header: Vec<u8>,
    pub last_usable: u64,
    pub backup_lba: u64,
    entries_lba: u64,
    entry_size: usize,
    pub entries: Vec<Entry>,
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Migration {
    Split,
    Resume,
}

impl Gpt {
    pub fn read<D: Read + Seek>(disk: &mut D) -> io::Result<Self> {
        let mut header = vec![0u8; SECTOR as usize];
        disk.seek(SeekFrom::Start(SECTOR))?;
        disk.read_exact(&mut header)?;
        if &header[0..8] != b"EFI PART" {
            return Err(invalid("no GPT on the disk"));
        }
        let header_size = le32(&header[12..]) as usize;
        if !(92..=SECTOR as usize).contains(&header_size) {
            return Err(invalid("bad GPT header size"));
        }
        let mut check = header[..header_size].to_vec();
        check[16..20].fill(0);
        if crc32(&check) != le32(&header[16..]) {
            return Err(invalid("GPT header checksum mismatch"));
        }
        let entries_lba = le64(&header[72..]);
        let count = le32(&header[80..]) as usize;
        let entry_size = le32(&header[84..]) as usize;
        if !(128..=4096).contains(&entry_size)
            || !entry_size.is_power_of_two()
            || count == 0
            || count > 1024
        {
            return Err(invalid("unsupported GPT entry layout"));
        }
        let sectors = disk.seek(SeekFrom::End(0))? / SECTOR;
        let table_sectors = ((count * entry_size) as u64).div_ceil(SECTOR);
        let first_usable = le64(&header[40..]);
        let last_usable = le64(&header[48..]);
        let backup_lba = le64(&header[32..]);
        if le64(&header[24..]) != 1
            || entries_lba < 2
            || backup_lba >= sectors
            || first_usable > last_usable
            || last_usable >= backup_lba.saturating_sub(table_sectors)
            || entries_lba > first_usable.saturating_sub(table_sectors)
        {
            return Err(invalid("invalid GPT metadata ranges"));
        }
        let mut raw = vec![0u8; count * entry_size];
        disk.seek(SeekFrom::Start(entries_lba * SECTOR))?;
        disk.read_exact(&mut raw)?;
        if crc32(&raw) != le32(&header[88..]) {
            return Err(invalid("GPT entry checksum mismatch"));
        }
        let gpt = Gpt {
            last_usable,
            backup_lba,
            entries_lba,
            entry_size,
            entries: raw.chunks(entry_size).map(Entry::parse).collect(),
            header,
        };
        gpt.validate_entries()?;
        Ok(gpt)
    }

    fn validate_entries(&self) -> io::Result<()> {
        let mut used: Vec<_> = self.entries.iter().filter(|e| e.is_used()).collect();
        used.sort_unstable_by_key(|e| e.first_lba);
        let mut next = le64(&self.header[40..]);
        for e in used {
            if e.first_lba < next || e.last_lba < e.first_lba || e.last_lba > self.last_usable {
                return Err(invalid("overlapping or out-of-range GPT partitions"));
            }
            next = e.last_lba + 1;
        }
        Ok(())
    }

    /// A third partition of the same type could be unrelated user data.
    /// Resume only the contiguous, named layout written by this tool.
    pub fn migration(&self) -> io::Result<Migration> {
        let [esp, a, b, rest @ ..] = self.entries.as_slice() else {
            return Err(invalid("GPT has no room for slot B"));
        };
        if self.entry_size != 128
            || esp.type_guid != ESP_TYPE
            || !a.is_used()
            || esp.last_lba >= a.first_lba
            || rest.iter().any(Entry::is_used)
        {
            return Err(invalid("unsupported migration layout"));
        }
        if !b.is_used() {
            return Ok(Migration::Split);
        }
        if a.name == "REDOX_A"
            && b.name == "REDOX_B"
            && b.type_guid == a.type_guid
            && b.first_lba == a.last_lba + 1
            && b.last_lba + 1 == (self.last_usable + 1) / MIB_SECTORS * MIB_SECTORS
        {
            Ok(Migration::Resume)
        } else {
            Err(invalid(
                "partition 3 does not match an interrupted migration",
            ))
        }
    }

    /// Write the entries and both headers (backup first, then primary).
    pub fn write<D: Write + Seek>(&self, disk: &mut D) -> io::Result<()> {
        self.validate_entries()?;
        let mut raw = vec![0u8; self.entries.len() * self.entry_size];
        for (e, b) in self.entries.iter().zip(raw.chunks_mut(self.entry_size)) {
            e.write(&mut b[..128]);
        }
        let entries_crc = crc32(&raw);
        let entry_sectors = (raw.len() as u64).div_ceil(SECTOR);
        let header_size = le32(&self.header[12..]) as usize;

        let make_header = |my_lba: u64, other_lba: u64, entries_lba: u64| {
            let mut h = self.header.clone();
            h[24..32].copy_from_slice(&my_lba.to_le_bytes());
            h[32..40].copy_from_slice(&other_lba.to_le_bytes());
            h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
            h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
            h[16..20].fill(0);
            let crc = crc32(&h[..header_size]);
            h[16..20].copy_from_slice(&crc.to_le_bytes());
            h
        };

        let backup_entries_lba = self.backup_lba - entry_sectors;
        disk.seek(SeekFrom::Start(backup_entries_lba * SECTOR))?;
        disk.write_all(&raw)?;
        disk.seek(SeekFrom::Start(self.backup_lba * SECTOR))?;
        disk.write_all(&make_header(self.backup_lba, 1, backup_entries_lba))?;

        disk.seek(SeekFrom::Start(self.entries_lba * SECTOR))?;
        disk.write_all(&raw)?;
        disk.seek(SeekFrom::Start(SECTOR))?;
        disk.write_all(&make_header(1, self.backup_lba, self.entries_lba))?;
        disk.flush()
    }
}

/// GPT type of the EFI system partition, as stored on disk.
pub const ESP_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn partition(name: &str, start: u64, end: u64) -> Entry {
        Entry {
            type_guid: if name == "EFI" { ESP_TYPE } else { [1; 16] },
            unique_guid: u128::from(start).to_le_bytes(),
            first_lba: start,
            last_lba: end,
            attributes: 0,
            name: name.into(),
        }
    }

    fn table() -> Gpt {
        let mut header = vec![0; 512];
        header[..8].copy_from_slice(b"EFI PART");
        header[12..16].copy_from_slice(&92_u32.to_le_bytes());
        header[40..48].copy_from_slice(&34_u64.to_le_bytes());
        header[48..56].copy_from_slice(&8158_u64.to_le_bytes());
        header[80..84].copy_from_slice(&4_u32.to_le_bytes());
        header[84..88].copy_from_slice(&128_u32.to_le_bytes());
        Gpt {
            header,
            last_usable: 8158,
            backup_lba: 8191,
            entries_lba: 2,
            entry_size: 128,
            entries: vec![
                partition("EFI", 34, 2047),
                partition("REDOX_A", 2048, 4095),
                partition("REDOX_B", 4096, 6143),
                Entry::parse(&[0; 128]),
            ],
        }
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn resume_only_a_matching_pair_of_slots() {
        let gpt = table();
        assert_eq!(gpt.migration().unwrap(), Migration::Resume);
        for b in [
            partition("DATA", 4096, 6143),
            partition("REDOX_B", 4097, 6143),
            partition("REDOX_B", 4096, 6142),
        ] {
            let mut disk = gpt.clone();
            disk.entries[2] = b;
            assert!(disk.migration().is_err());
        }
        let mut disk = gpt.clone();
        disk.entries[2] = disk.entries[3].clone();
        assert_eq!(disk.migration().unwrap(), Migration::Split);
        disk.entries[3] = partition("DATA", 7000, 8000);
        assert!(disk.migration().is_err());
        disk.entries.truncate(2);
        assert!(disk.migration().is_err());
    }

    #[test]
    fn validate_before_writing_either_copy() {
        for (start, end) in [(2047, 4095), (2048, 1024), (2048, 4096), (2048, 8159)] {
            let mut disk = Cursor::new(Vec::new());
            let mut gpt = table();
            gpt.entries[1] = partition("REDOX_A", start, end);
            assert!(gpt.write(&mut disk).is_err());
            assert!(disk.into_inner().is_empty());
        }
    }

    #[test]
    fn round_trip_then_reject_truncated_disk_and_misplaced_table() {
        let mut disk = Cursor::new(Vec::new());
        let mut gpt = table();
        gpt.write(&mut disk).unwrap();
        assert_eq!(Gpt::read(&mut disk).unwrap().entries, gpt.entries);
        disk.get_mut().truncate(8191 * 512);
        assert!(Gpt::read(&mut disk).is_err());
        gpt.entries_lba = 34;
        gpt.write(&mut disk).unwrap();
        assert!(Gpt::read(&mut disk).is_err());
    }
}
