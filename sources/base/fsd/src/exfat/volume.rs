//! Cluster level access to an exFAT volume: the FAT, the allocation bitmap
//! and cluster chains.
//!
//! Every change goes straight to the device cache, so what is in memory
//! never differs from what the next flush writes. If a write fails or the
//! on-disk state turns out not to match what the code expects (say, freeing a
//! cluster that is already free) the volume is "poisoned": nothing more is
//! written and the VolumeDirty flag stays set so that fsck runs next time.

use std::io::{Seek, SeekFrom, Write};

use syscall::error::*;

use super::disk::*;
use crate::dev::Dev;
use crate::fat::ioerr;

/// The clusters of a file or directory, as runs of consecutive clusters.
#[derive(Clone, Debug, Default)]
pub struct Chain {
    /// NoFatChain: the clusters are consecutive and the FAT is not used.
    pub contig: bool,
    runs: Vec<(u32, u32)>,
    /// Number of clusters up to the end of each run.
    ends: Vec<u64>,
}

impl Chain {
    pub fn clusters(&self) -> u64 {
        self.ends.last().copied().unwrap_or(0)
    }

    pub fn first(&self) -> u32 {
        self.runs.first().map_or(0, |r| r.0)
    }

    pub fn last(&self) -> Option<u32> {
        self.runs.last().map(|&(s, l)| s + (l - 1))
    }

    pub fn runs(&self) -> &[(u32, u32)] {
        &self.runs
    }

    pub fn push(&mut self, start: u32, len: u32) {
        if len == 0 {
            return;
        }
        let total = self.clusters() + u64::from(len);
        if let Some(last) = self.runs.last_mut() {
            if u64::from(last.0) + u64::from(last.1) == u64::from(start) {
                last.1 += len;
                *self.ends.last_mut().unwrap() = total;
                return;
            }
        }
        self.runs.push((start, len));
        self.ends.push(total);
    }

    /// The cluster holding cluster number `idx` of the chain, and how many
    /// consecutive clusters start there.
    pub fn find(&self, idx: u64) -> Option<(u32, u64)> {
        let i = self.ends.partition_point(|&e| e <= idx);
        let &(start, len) = self.runs.get(i)?;
        let run_start = if i == 0 { 0 } else { self.ends[i - 1] };
        let off = idx - run_start;
        Some((start + off as u32, u64::from(len) - off))
    }

    /// Keeps the first `keep` clusters and returns the rest.
    fn split_off(&mut self, keep: u64) -> Vec<(u32, u32)> {
        let mut removed = Vec::new();
        while let Some(&(s, l)) = self.runs.last() {
            let total = self.clusters();
            let run_start = total - u64::from(l);
            if run_start >= keep {
                removed.push((s, l));
                self.runs.pop();
                self.ends.pop();
            } else {
                if total > keep {
                    let k = (keep - run_start) as u32;
                    removed.push((s + k, l - k));
                    self.runs.last_mut().unwrap().1 = k;
                    *self.ends.last_mut().unwrap() = keep;
                }
                break;
            }
        }
        removed.reverse();
        removed
    }
}

pub struct Volume {
    dev: Dev,
    pub boot: Boot,
    /// Cluster size in bytes.
    pub cs: u64,
    shift: u32,
    heap: u64,
    fat: u64,
    bitmap: Vec<u8>,
    bitmap_chain: Chain,
    pub free: u32,
    /// Where the next allocation starts looking.
    hint: u32,
    pub writable: bool,
    pub poisoned: bool,
    zeros: Vec<u8>,
}

impl Volume {
    pub fn new(dev: Dev, boot: Boot, writable: bool) -> Self {
        let ss = boot.sector_shift;
        let active = if boot.fats == 2 {
            u64::from(boot.flags & ACTIVE_FAT)
        } else {
            0
        };
        Self {
            dev,
            cs: boot.cluster_size(),
            shift: ss + boot.cluster_shift,
            heap: u64::from(boot.heap_offset) << ss,
            fat: (u64::from(boot.fat_offset) + active * u64::from(boot.fat_length)) << ss,
            bitmap: Vec::new(),
            bitmap_chain: Chain::default(),
            free: 0,
            hint: 2,
            writable,
            poisoned: false,
            zeros: Vec::new(),
            boot,
        }
    }

    fn max_cluster(&self) -> u32 {
        self.boot.cluster_count + 1
    }

    pub fn is_cluster(&self, c: u32) -> bool {
        c >= 2 && c <= self.max_cluster()
    }

    fn pos(&self, c: u32) -> u64 {
        self.heap + (u64::from(c - 2) << self.shift)
    }

    /// Records an inconsistency found while changing the volume and stops
    /// all further writes.
    pub fn fault(&mut self, msg: &str) -> Error {
        log::error!("exfat: {msg}; no further changes will be made");
        self.poisoned = true;
        Error::new(EIO)
    }

    pub fn read(&self, pos: u64, buf: &mut [u8]) -> Result<()> {
        self.dev.read_at(pos, buf).map_err(|err| {
            log::error!("exfat: read at {pos} failed: {err}");
            ioerr(err)
        })
    }

    pub fn write(&mut self, pos: u64, buf: &[u8]) -> Result<()> {
        if !self.writable || self.poisoned {
            return Err(Error::new(EROFS));
        }
        let res = self
            .dev
            .seek(SeekFrom::Start(pos))
            .and_then(|_| self.dev.write_all(buf));
        res.map_err(|err| {
            log::error!("exfat: write at {pos} failed: {err}; no further changes will be made");
            self.poisoned = true;
            ioerr(err)
        })
    }

    pub fn flush(&mut self) -> Result<()> {
        self.dev.flush_all().map_err(|err| {
            log::error!("exfat: write-back failed: {err}");
            self.poisoned = true;
            ioerr(err)
        })
    }

    /// Writes VolumeFlags in the main boot sector (not covered by the boot
    /// checksum, and never written to the backup).
    pub fn write_flags(&mut self, flags: u16) -> Result<()> {
        self.write(106, &flags.to_le_bytes())?;
        self.boot.flags = flags;
        Ok(())
    }

    /// Updates PercentInUse in the main boot sector.
    pub fn write_percent(&mut self) -> Result<()> {
        let cc = u64::from(self.boot.cluster_count);
        let used = cc - u64::from(self.free);
        let percent = (used * 100 / cc) as u8;
        if percent != self.boot.percent {
            self.write(112, &[percent])?;
            self.boot.percent = percent;
        }
        Ok(())
    }

    fn fat_get(&self, c: u32) -> Result<u32> {
        let mut b = [0u8; 4];
        self.read(self.fat + u64::from(c) * 4, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn fat_write(&mut self, c: u32, vals: &[u32]) -> Result<()> {
        let buf: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.write(self.fat + u64::from(c) * 4, &buf)
    }

    /// Links the runs into one FAT chain that continues with `then`.
    fn link(&mut self, runs: &[(u32, u32)], then: u32) -> Result<()> {
        for (i, &(s, l)) in runs.iter().enumerate() {
            let next = runs.get(i + 1).map_or(then, |r| r.0);
            let vals: Vec<u32> = (1..l).map(|k| s + k).chain([next]).collect();
            self.fat_write(s, &vals)?;
        }
        Ok(())
    }

    /// The chain of a stream of `n` clusters.
    pub fn load_chain(&self, first: u32, n: u64, contig: bool) -> Result<Chain> {
        let mut chain = Chain {
            contig,
            ..Chain::default()
        };
        if n == 0 {
            return Ok(chain);
        }
        let corrupt = |what: &str| {
            log::error!("exfat: cluster chain at {first} ({n} clusters): {what}");
            Err(Error::new(EIO))
        };
        // A chain cannot hold more clusters than are allocated; this also
        // bounds the memory a damaged DataLength can make us use.
        let limit = if self.bitmap.is_empty() {
            u64::from(self.boot.cluster_count)
        } else {
            u64::from(self.boot.cluster_count - self.free)
        };
        if n > limit {
            return corrupt("longer than the allocated space");
        }
        if contig {
            if !self.is_cluster(first) || u64::from(first) + n - 1 > u64::from(self.max_cluster()) {
                return corrupt("outside the cluster heap");
            }
            chain.push(first, n as u32);
            return Ok(chain);
        }
        let mut c = first;
        for i in 0..n {
            if !self.is_cluster(c) {
                return corrupt(&format!("invalid cluster {c:#x}"));
            }
            chain.push(c, 1);
            let next = self.fat_get(c)?;
            if i + 1 < n {
                c = next;
            } else if next != FAT_EOC {
                log::warn!("exfat: cluster chain at {first} is longer than its data");
            }
        }
        Ok(chain)
    }

    /// A chain that is only terminated in the FAT (the root directory).
    pub fn load_open_chain(&self, first: u32) -> Result<Chain> {
        let mut chain = Chain::default();
        let max = MAX_DIR_SIZE >> self.shift;
        let mut c = first;
        loop {
            if !self.is_cluster(c) || chain.clusters() >= max.max(1) {
                log::error!("exfat: bad cluster chain at {first}");
                return Err(Error::new(EIO));
            }
            chain.push(c, 1);
            c = self.fat_get(c)?;
            if c == FAT_EOC {
                return Ok(chain);
            }
        }
    }

    /// Calls `f` with the disk position and length of each contiguous piece
    /// of `len` bytes of the chain starting at byte `off`.
    fn spans(
        &self,
        chain: &Chain,
        off: u64,
        len: u64,
        mut f: impl FnMut(u64, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let end = off.checked_add(len).ok_or(Error::new(EIO))?;
        if end > chain.clusters() << self.shift {
            log::error!("exfat: access past the end of a cluster chain");
            return Err(Error::new(EIO));
        }
        let mut done = 0;
        while done < len {
            let pos = off + done;
            let within = pos & (self.cs - 1);
            let (c, avail) = chain.find(pos >> self.shift).ok_or(Error::new(EIO))?;
            let n = ((avail << self.shift) - within).min(len - done);
            f(self.pos(c) + within, done, n)?;
            done += n;
        }
        Ok(())
    }

    pub fn read_chain(&self, chain: &Chain, off: u64, buf: &mut [u8]) -> Result<()> {
        self.spans(chain, off, buf.len() as u64, |pos, at, n| {
            self.read(pos, &mut buf[at as usize..(at + n) as usize])
        })
    }

    pub fn write_chain(&mut self, chain: &Chain, off: u64, buf: &[u8]) -> Result<()> {
        let mut pieces = Vec::new();
        self.spans(chain, off, buf.len() as u64, |pos, at, n| {
            pieces.push((pos, at as usize, n as usize));
            Ok(())
        })?;
        for (pos, at, n) in pieces {
            self.write(pos, &buf[at..at + n])?;
        }
        Ok(())
    }

    pub fn zero_chain(&mut self, chain: &Chain, off: u64, len: u64) -> Result<()> {
        const ZEROS: usize = 256 * 1024;
        if self.zeros.is_empty() {
            self.zeros = vec![0; ZEROS];
        }
        let zeros = std::mem::take(&mut self.zeros);
        let mut done = 0;
        let mut res = Ok(());
        while done < len && res.is_ok() {
            let n = (len - done).min(ZEROS as u64);
            res = self.write_chain(chain, off + done, &zeros[..n as usize]);
            done += n;
        }
        self.zeros = zeros;
        res
    }

    /// Loads the allocation bitmap.
    pub fn load_bitmap(&mut self, first: u32, len: u64) -> Result<()> {
        let cc = u64::from(self.boot.cluster_count);
        let need = cc.div_ceil(8);
        if len < need {
            log::error!("exfat: allocation bitmap too small ({len} bytes)");
            return Err(Error::new(EIO));
        }
        let chain = self.load_chain(first, len.div_ceil(self.cs), false)?;
        let mut bitmap = vec![0u8; need as usize];
        self.read_chain(&chain, 0, &mut bitmap)?;
        let mut used: u64 = bitmap.iter().map(|b| u64::from(b.count_ones())).sum();
        // Bits past the last cluster do not count.
        for i in cc..need * 8 {
            if bitmap[(i / 8) as usize] & (1 << (i % 8)) != 0 {
                used -= 1;
            }
        }
        self.free = (cc - used) as u32;
        self.bitmap = bitmap;
        self.bitmap_chain = chain;
        Ok(())
    }

    pub fn is_used(&self, c: u32) -> bool {
        let i = (c - 2) as usize;
        self.bitmap[i / 8] & (1 << (i % 8)) != 0
    }

    /// Whether every cluster of the chain is marked as allocated.
    pub fn all_used(&self, chain: &Chain) -> bool {
        chain
            .runs
            .iter()
            .all(|&(s, l)| (s..s + l).all(|c| self.is_cluster(c) && self.is_used(c)))
    }

    /// Whether the chain may be changed: all of its clusters are marked as
    /// allocated and none appears twice (a loop in the FAT). Otherwise the
    /// volume is inconsistent, and changing the chain could hand clusters
    /// of one file to another.
    pub fn sound(&self, chain: &Chain) -> bool {
        if self.bitmap.is_empty() {
            return false;
        }
        let mut runs = chain.runs.clone();
        runs.sort_unstable();
        let overlap = runs
            .windows(2)
            .any(|w| u64::from(w[0].0) + u64::from(w[0].1) > u64::from(w[1].0));
        !overlap && self.all_used(chain)
    }

    pub fn bitmap_chain(&self) -> &Chain {
        &self.bitmap_chain
    }

    /// Marks `len` clusters from `start` as used or free, checking that
    /// they were not already.
    fn mark(&mut self, start: u32, len: u32, used: bool) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        if start < 2 || u64::from(start) + u64::from(len) > u64::from(self.max_cluster()) + 1 {
            return Err(self.fault(&format!("cluster run {start}+{len} out of range")));
        }
        if let Some(c) = (start..start + len).find(|&c| self.is_used(c) == used) {
            let what = if used { "allocated" } else { "free" };
            return Err(self.fault(&format!("cluster {c} is already {what}")));
        }
        for c in start..start + len {
            let i = (c - 2) as usize;
            self.bitmap[i / 8] ^= 1 << (i % 8);
        }
        if used {
            self.free -= len;
        } else {
            self.free += len;
        }
        let lo = ((start - 2) / 8) as usize;
        let hi = ((start - 2 + len - 1) / 8) as usize;
        let bytes = self.bitmap[lo..=hi].to_vec();
        let chain = std::mem::take(&mut self.bitmap_chain);
        let res = self.write_chain(&chain, lo as u64, &bytes);
        self.bitmap_chain = chain;
        res
    }

    /// First free cluster in `from..to`.
    fn next_free(&self, mut c: u32, to: u32) -> Option<u32> {
        while c < to {
            let i = c - 2;
            if i.is_multiple_of(8) && c + 8 <= to && self.bitmap[(i / 8) as usize] == 0xFF {
                c += 8;
                continue;
            }
            if !self.is_used(c) {
                return Some(c);
            }
            c += 1;
        }
        None
    }

    /// Number of free clusters from `c` on, up to `max`.
    fn free_run(&self, c: u32, max: u32) -> u32 {
        let end = self.max_cluster() + 1;
        let mut n = 0;
        while n < max && c + n < end && !self.is_used(c + n) {
            n += 1;
        }
        n
    }

    /// Start of `n` consecutive free clusters, looking from `from` on first.
    fn find_run(&self, n: u32, from: u32) -> Option<u32> {
        let end = self.max_cluster() + 1;
        let scan = |lo: u32, hi: u32| {
            let mut c = lo;
            while let Some(s) = self.next_free(c, hi) {
                let len = self.free_run(s, n);
                if len == n {
                    return Some(s);
                }
                c = s + len;
            }
            None
        };
        scan(from, end).or_else(|| scan(2, from.min(end)))
    }

    /// `n` free clusters in as few runs as come up, looking from `from`.
    fn gather(&self, n: u32, from: u32) -> Vec<(u32, u32)> {
        let end = self.max_cluster() + 1;
        let mut runs = Vec::new();
        let mut left = n;
        for (lo, hi) in [(from, end), (2, from)] {
            let mut c = lo;
            while left > 0 {
                let Some(s) = self.next_free(c, hi) else {
                    break;
                };
                let len = self.free_run(s, left.min(hi - s));
                runs.push((s, len));
                left -= len;
                c = s + len;
            }
        }
        runs
    }

    /// Adds `add` clusters to the end of the chain. Fails with ENOSPC before
    /// changing anything if there is not enough room. A NoFatChain chain
    /// stays one if it can grow in place, and becomes a FAT chain otherwise.
    pub fn grow(&mut self, chain: &mut Chain, add: u64) -> Result<()> {
        if add == 0 {
            return Ok(());
        }
        if add > u64::from(self.free) {
            return Err(Error::new(ENOSPC));
        }
        let add = add as u32;
        if let Some(last) = chain.last() {
            if last < self.max_cluster() && self.free_run(last + 1, add) == add {
                self.mark(last + 1, add, true)?;
                if !chain.contig {
                    self.link(&[(last, add + 1)], FAT_EOC)?;
                }
                chain.push(last + 1, add);
                self.hint = last + 1 + add;
                return Ok(());
            }
        }
        let from = if self.hint > self.max_cluster() {
            2
        } else {
            self.hint
        };
        let runs = match self.find_run(add, from) {
            Some(s) => vec![(s, add)],
            None => self.gather(add, from),
        };
        if runs.iter().map(|r| u64::from(r.1)).sum::<u64>() != u64::from(add) {
            return Err(self.fault("free cluster count does not match the bitmap"));
        }
        for &(s, l) in &runs {
            self.mark(s, l, true)?;
        }
        if chain.clusters() == 0 {
            chain.contig = runs.len() == 1;
            if !chain.contig {
                self.link(&runs, FAT_EOC)?;
            }
        } else {
            if chain.contig {
                // Fragmented from now on: the existing clusters need FAT
                // entries too.
                let old = chain.runs.clone();
                self.link(&old, runs[0].0)?;
                chain.contig = false;
            } else {
                self.fat_write(chain.last().unwrap(), &[runs[0].0])?;
            }
            self.link(&runs, FAT_EOC)?;
        }
        let &(s, l) = runs.last().unwrap();
        self.hint = s + l;
        for (s, l) in runs {
            chain.push(s, l);
        }
        Ok(())
    }

    /// Frees everything after the first `keep` clusters of the chain.
    pub fn shrink(&mut self, chain: &mut Chain, keep: u64) -> Result<()> {
        if keep >= chain.clusters() {
            return Ok(());
        }
        let mut rest = chain.clone();
        let removed = rest.split_off(keep);
        for &(s, l) in &removed {
            if let Some(c) = (s..s + l).find(|&c| !self.is_cluster(c) || !self.is_used(c)) {
                return Err(self.fault(&format!("cluster {c} of a chain is not allocated")));
            }
        }
        if !chain.contig {
            if let Some(last) = rest.last() {
                self.fat_write(last, &[FAT_EOC])?;
            }
            // Not required, but leaves no stale links behind.
            for &(s, l) in &removed {
                self.fat_write(s, &vec![0; l as usize])?;
            }
        }
        for &(s, l) in &removed {
            self.mark(s, l, false)?;
        }
        if rest.clusters() == 0 {
            rest.contig = false;
        }
        *chain = rest;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains() {
        let mut c = Chain::default();
        c.push(10, 2);
        c.push(12, 3);
        c.push(20, 1);
        c.push(30, 4);
        assert_eq!(c.runs(), &[(10, 5), (20, 1), (30, 4)]);
        assert_eq!(c.clusters(), 10);
        assert_eq!(c.find(0), Some((10, 5)));
        assert_eq!(c.find(4), Some((14, 1)));
        assert_eq!(c.find(5), Some((20, 1)));
        assert_eq!(c.find(7), Some((31, 3)));
        assert_eq!(c.find(10), None);
        assert_eq!(c.last(), Some(33));
        let mut d = c.clone();
        assert_eq!(d.split_off(7), vec![(31, 3)]);
        assert_eq!(d.runs(), &[(10, 5), (20, 1), (30, 1)]);
        assert_eq!(d.split_off(3), vec![(13, 2), (20, 1), (30, 1)]);
        assert_eq!(d.clusters(), 3);
        assert_eq!(d.split_off(0), vec![(10, 3)]);
        assert_eq!(d.clusters(), 0);
        assert_eq!(c.split_off(10), vec![]);
    }
}
