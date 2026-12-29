use std::io::{self, Read, Seek};

pub use gpt::disk::LogicalBlockSize;
use uuid::Uuid;

/// A union of the MBR and GPT partition entry
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Partition {
    /// The starting logical block number
    pub start_lba: u64,
    /// The size of the partition in sectors
    pub size: u64,
    pub flags: Option<u64>,
    pub name: Option<String>,
    pub uuid: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartitionTableKind {
    Mbr,
    Gpt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartitionTable {
    pub partitions: Vec<Partition>,
    pub kind: PartitionTableKind,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn get_gpt_partitions<D: Read + Seek>(
    device: &mut D,
    sector_size: LogicalBlockSize,
    blocks: u64,
    header: &gpt::header::Header,
) -> io::Result<PartitionTable> {
    // gpt 3.1's file_read_partitions scans records in 128-byte steps.
    // Don't let a different stride or an array extending into the data
    // region give partitions different boundaries from the on-disk ones.
    let bytes = u64::from(header.num_parts) * u64::from(header.part_size);
    let sectors = bytes.div_ceil(sector_size.into());
    if header.part_size != 128
        || header.num_parts == 0
        || header.part_start < 2
        || header
            .part_start
            .checked_add(sectors)
            .is_none_or(|end| end > header.first_usable)
        || header.first_usable > header.last_usable
        || header.last_usable >= blocks
    {
        return Err(invalid(
            "GPT entry array or usable range does not fit the device",
        ));
    }

    let entries = gpt::partition::file_read_partitions(device, header, sector_size)?;
    let mut partitions = Vec::with_capacity(entries.len());
    for part in entries.into_values() {
        if part.first_lba < header.first_usable
            || part.last_lba > header.last_usable
            || part.first_lba > part.last_lba
        {
            return Err(invalid("partition outside the GPT usable range"));
        }
        partitions.push(Partition {
            flags: Some(part.flags),
            size: part.last_lba - part.first_lba + 1,
            name: Some(part.name),
            uuid: Some(part.part_guid),
            start_lba: part.first_lba,
        });
    }
    Ok(PartitionTable {
        partitions,
        kind: PartitionTableKind::Gpt,
    })
}

fn get_mbr_partitions<D: Read + Seek>(
    device: &mut D,
    blocks: u64,
) -> io::Result<Option<PartitionTable>> {
    let Some(header) = crate::mbr::read_header(device)? else {
        return Ok(None);
    };
    for part in header.partitions() {
        if part.sys_id == 0xee {
            return Err(invalid("protective MBR without a readable GPT"));
        }
        if u64::from(part.rel_sector) + u64::from(part.len) > blocks {
            return Err(invalid("MBR partition extends beyond the device"));
        }
    }
    Ok(Some(PartitionTable {
        kind: PartitionTableKind::Mbr,
        partitions: header
            .partitions()
            .map(|partition: crate::mbr::Entry| Partition {
                name: None,
                uuid: None,  // TODO: Some kind of one-way conversion should be possible
                flags: None, // TODO
                size: partition.len.into(),
                start_lba: partition.rel_sector.into(),
            })
            .collect(),
    }))
}
/// Read a table on a seekable device with a known length. Reject an
/// invalid table as a unit to preserve device numbering.
pub fn get_partitions<D: Read + Seek>(
    device: &mut D,
    sector_size: LogicalBlockSize,
) -> io::Result<Option<PartitionTable>> {
    let blocks = device.seek(io::SeekFrom::End(0))? / u64::from(sector_size);
    match gpt::header::read_header_from_arbitrary_device(device, sector_size) {
        Ok(header) => get_gpt_partitions(device, sector_size, blocks, &header).map(Some),
        Err(_) => get_mbr_partitions(device, blocks),
    }
}

impl Partition {
    pub fn to_offset(&self, sector_size: LogicalBlockSize) -> u64 {
        let blksize: u64 = sector_size.into();
        self.start_lba * blksize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpt_records_must_fit_the_declared_usable_range() {
        let mut file = std::fs::File::open("resources/disk.img").unwrap();
        let bs = LogicalBlockSize::Lb512;
        let mut h = gpt::header::read_header_from_arbitrary_device(&mut file, bs).unwrap();
        let blocks = file.metadata().unwrap().len() / u64::from(bs);
        for (first, last, stride) in [
            (35, 990, 128),
            (34, 989, 128),
            (33, 990, 128),
            (34, 990, 256),
        ] {
            h.first_usable = first;
            h.last_usable = last;
            h.part_size = stride;
            let err = get_gpt_partitions(&mut file, bs, blocks, &h).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
    }
}
