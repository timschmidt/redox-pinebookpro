//! Only for a disposable QEMU virt guest, driven by test-redox-qemu.py.
//! Request actual scheme handles. The host drives GICv2 pins or sets
//! GICv3 pending bits, then signals over serial or a barrier IRQ.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

fn request(dir: &Path, cells: &str) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(cells))
}

fn shared(dir: &Path, id: u32) -> File {
    let irq = request(dir, &format!("0,{},4/shared", id - 32)).unwrap();
    assert_eq!(irq.metadata().unwrap().ino(), u64::from(id));
    assert_eq!(read_count(&irq), None);
    irq
}

fn read_count(mut irq: &File) -> Option<usize> {
    let mut data = [0; size_of::<usize>()];
    match irq.read(&mut data).unwrap() {
        0 => None,
        n if n == data.len() => Some(usize::from_ne_bytes(data)),
        n => panic!("short IRQ read of {n} bytes"),
    }
}

fn pending(irq: &File) -> usize {
    let start = Instant::now();
    loop {
        if let Some(count) = read_count(irq) {
            return count;
        }
        assert!(start.elapsed().as_secs() < 5, "missing interrupt");
        sleep(Duration::from_millis(2));
    }
}

fn ack(mut irq: &File, count: usize) {
    assert_eq!(irq.write(&count.to_ne_bytes()).unwrap(), size_of::<usize>());
    assert_eq!(read_count(irq), None);
}

fn wait_host() {
    let mut reply = String::new();
    io::stdin().read_line(&mut reply).unwrap();
    assert_eq!(reply.trim(), "go");
}

fn counts(id: u32) -> (usize, usize) {
    let line = fs::read_to_string("/scheme/sys/irq").unwrap();
    let count = line
        .lines()
        .find_map(|s| s.strip_prefix(&format!("{id}: ")))
        .unwrap();
    let stats = fs::read_to_string("/scheme/sys/stat").unwrap();
    let irqs = stats.lines().find_map(|s| s.strip_prefix("IRQs ")).unwrap();
    let field = irqs.split_whitespace().nth(id as usize + 1).unwrap();
    (count.parse().unwrap(), field.parse().unwrap())
}

// Two unrelated level-triggered SPIs. The ordinary interrupt must
// remain pending until the selected line wakes the BSP. Neither may be
// acknowledged on behalf of this process.
fn freeze(dir: &Path) {
    let before = [counts(286), counts(287)];
    let normal = shared(dir, 286);
    let wake = shared(dir, 287);
    fs::write("/scheme/sys/freeze", b"timeout=5 wake-spi=287").unwrap();
    let first = pending(&normal);
    let second = pending(&wake);
    assert_eq!(first, before[0].0 + 1);
    assert_eq!(second, before[1].0 + 1);
    println!("PBP_WAKE_HELD");
    wait_host();
    ack(&normal, first);
    ack(&wake, second);
    for (id, (scheme, hardware)) in [286, 287].into_iter().zip(before) {
        assert_eq!(counts(id), (scheme + 1, hardware + 1));
    }
    println!("PBP_WAKE_DELIVERED");
}

fn main() {
    let pins = match std::env::args().nth(1).as_deref() {
        Some("--qemu-v2") => true,
        Some("--qemu-v3" | "--qemu-freeze") => false,
        _ => panic!("requires a QEMU test harness"),
    };
    let dirs: Vec<_> = fs::read_dir("/scheme/irq")
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b"phandle-")
        })
        .collect();
    assert_eq!(dirs.len(), 1);
    let dir = &dirs[0];
    if std::env::args().nth(1).as_deref() == Some("--qemu-freeze") {
        return freeze(dir);
    }
    let phandle: u32 = dir
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("phandle-")
        .unwrap()
        .parse()
        .unwrap();
    let metadata = dir.metadata().unwrap();
    assert!(metadata.is_dir());
    assert_eq!(metadata.ino() as u32, phandle);
    assert!(fs::read_dir(dir).unwrap().next().is_none());
    let overflow = u64::from(phandle) + (1 << 32);
    assert!(fs::metadata(format!("/scheme/irq/phandle-{overflow}")).is_err());
    for invalid in ["cpu-", "cpu-0", "cpu-xyz"] {
        assert!(fs::metadata(Path::new("/scheme/irq").join(invalid)).is_err());
    }
    for invalid in ["0,256,4", "0,988,4", "1,16,4", "0,4294967295,4"] {
        assert!(request(dir, invalid).is_err(), "accepted {invalid}");
    }
    let barrier = (!pins).then(|| shared(dir, 286));
    for id in [223, 224, 255, 256, 287] {
        let (scheme, hardware) = counts(id);
        let first = shared(dir, id);
        let second = shared(dir, id);
        assert!(request(dir, &format!("0,{},4", id - 32)).is_err());
        println!("PBP_IRQ_ARM {id}");
        let count = pending(&first);
        assert_eq!(count, scheme + 1);
        assert_eq!(pending(&second), count);
        ack(&first, count);
        // The GICv2 pin is still asserted. On GICv3 the host pends a
        // second interrupt before signalling on a different SPI.
        println!("PBP_IRQ_HELD {id}");
        if let Some(b) = &barrier {
            ack(b, pending(b));
        } else {
            wait_host();
        }
        assert_eq!(read_count(&first), None);
        assert_eq!(read_count(&second), Some(count));
        drop(second);
        assert_eq!(pending(&first), count + 1);
        if pins {
            println!("PBP_IRQ_LOW {id}");
            wait_host();
        }
        ack(&first, count + 1);
        // A late joiner should only see the next interrupt.
        let third = shared(dir, id);
        println!("PBP_IRQ_READY {id}");
        assert_eq!(pending(&third), count + 2);
        assert_eq!(pending(&first), count + 2);
        if pins {
            println!("PBP_IRQ_END {id}");
            wait_host();
        }
        ack(&third, count + 2);
        ack(&first, count + 2);
        drop(first);
        drop(third);
        assert_eq!(counts(id), (scheme + 3, hardware + 3));
        println!("PBP_IRQ_CLOSED {id}");
        if let Some(b) = &barrier {
            ack(b, pending(b));
        } else {
            wait_host();
        }
    }
    println!("PBP_IRQ_OK");
}
