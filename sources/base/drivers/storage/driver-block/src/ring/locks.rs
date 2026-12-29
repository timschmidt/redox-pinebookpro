//! An open disk can outlive its descriptor via a fixed file table or a
//! pending command. A lease is shared by all three on the local executor.

use std::rc::{Rc, Weak};

#[derive(Default)]
pub(super) struct DiskLocks {
    held: Vec<(u32, Option<usize>, Weak<()>)>,
}

impl DiskLocks {
    pub(super) fn acquire(&mut self, disk: u32, part: Option<usize>) -> Option<Rc<()>> {
        self.held.retain(|(_, _, lease)| lease.strong_count() != 0);
        if self.held.iter().any(|&(number, partition, _)| {
            disk == number && (part.is_none() || partition.is_none() || part == partition)
        }) {
            return None;
        }

        let lease = Rc::new(());
        self.held.push((disk, part, Rc::downgrade(&lease)));
        Some(lease)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts_are_symmetric_and_local_to_a_disk() {
        let mut locks = DiskLocks::default();
        let disk = locks.acquire(1, None).unwrap();
        let other = locks.acquire(2, Some(0)).unwrap();
        assert!(locks.acquire(1, None).is_none());
        assert!(locks.acquire(1, Some(0)).is_none());
        assert!(locks.acquire(2, None).is_none());
        assert!(locks.acquire(2, Some(0)).is_none());
        assert!(locks.acquire(2, Some(1)).is_some());
        drop(disk);
        assert!(locks.acquire(1, Some(0)).is_some());
        drop(other);
        assert!(locks.acquire(2, None).is_some());
    }

    #[test]
    fn registered_files_and_outstanding_requests_retain_the_lock() {
        let mut locks = DiskLocks::default();
        let descriptor = locks.acquire(1, Some(2)).unwrap();
        let registered = descriptor.clone();
        drop(descriptor);
        assert!(locks.acquire(1, None).is_none());
        assert!(locks.acquire(1, Some(2)).is_none());
        let request = registered.clone();
        drop(registered);
        assert!(locks.acquire(1, None).is_none());
        drop(request);
        let next = locks.acquire(1, None).unwrap();
        assert_eq!(locks.held.len(), 1);
        drop(next);
    }
}
