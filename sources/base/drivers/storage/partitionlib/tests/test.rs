use std::fs::File;

use partitionlib::{
    get_partitions, LogicalBlockSize, Partition, PartitionTable, PartitionTableKind,
};

fn get_partitions_from_file(path: &str) -> PartitionTable {
    let mut file = File::open(path).unwrap();
    get_partitions(&mut file, LogicalBlockSize::Lb512)
        .unwrap()
        .unwrap()
}

// NOTE: The following tests rely on outside resource files being correct.
#[test]
fn gpt() {
    let table = get_partitions_from_file("./resources/disk.img");
    assert_eq!(table.kind, PartitionTableKind::Gpt);
    assert_eq!(
        &table.partitions,
        &[Partition {
            flags: Some(0),
            name: Some("bug".to_owned()),
            uuid: Some(uuid::Uuid::parse_str("b665fba9-74d5-4069-a6b9-5ba3a164fdfe").unwrap()), // Microsoft basic data
            size: 957,
            start_lba: 34,
        }]
    );
}

#[test]
fn mbr() {
    let table = get_partitions_from_file("./resources/disk_mbr.img");
    assert_eq!(table.kind, PartitionTableKind::Mbr);
    assert_eq!(
        &table.partitions,
        &[Partition {
            flags: None,
            name: None,
            uuid: None,
            size: 3,
            start_lba: 1,
        }]
    );
}

fn check_invalid(data: &[u8]) {
    let err = get_partitions(&mut std::io::Cursor::new(data), LogicalBlockSize::Lb512).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn truncated_devices_do_not_publish_partial_partitions() {
    for name in ["disk.img", "disk_mbr.img"] {
        let mut data = std::fs::read(format!("./resources/{name}")).unwrap();
        data.truncate(data.len() / 2);
        check_invalid(&data);
    }
}

#[test]
fn protective_mbr_is_never_a_data_partition() {
    let mut data = std::fs::read("./resources/disk.img").unwrap();
    // Bad array CRC with an intact GPT header.
    data[2 * 512] ^= 1;
    // gpt 3.1 returns its own CRC error with ErrorKind::Other.
    assert!(get_partitions(&mut std::io::Cursor::new(&data), LogicalBlockSize::Lb512).is_err());
    // A broken header cannot turn type 0xee into a usable volume either.
    data[446 + 4] = 0xee;
    data[512] ^= 1;
    check_invalid(&data);
}

#[test]
fn mbr_uses_the_logical_block_size_and_ignores_unused_entries() {
    let mut data = std::fs::read("./resources/disk_mbr.img").unwrap();
    data.resize(4 * 4096, 0);
    // Unused MBR record with stale starting LBA and length.
    data[462 + 8..462 + 16].fill(0xff);
    let parse =
        |bytes: &[u8]| get_partitions(&mut std::io::Cursor::new(bytes), LogicalBlockSize::Lb4096);
    assert_eq!(parse(&data).unwrap().unwrap().partitions.len(), 1);
    assert_eq!(
        parse(&data[..data.len() - 1]).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    data[462 + 4] = 0x83;
    assert_eq!(
        parse(&data).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
}
