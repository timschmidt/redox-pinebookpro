//! exFAT (read-write), following the Microsoft exFAT specification.
//!
//! Everything is written through to the device cache as soon as it changes,
//! so the directory cache here can be dropped at any time. While mounted
//! read-write the VolumeDirty flag is set; it is cleared at shutdown after
//! everything has been written back, unless something went wrong or the
//! volume was already dirty when mounted.
//!
//! A volume that was not cleanly unmounted (a card pulled out while mounted)
//! is still mounted read-write, as Linux does, because nothing on Redox
//! could ever clean it otherwise: the allocation check that runs before the
//! first change refuses to write if the volume is inconsistent, and the
//! dirty flag is kept so that fsck elsewhere still looks at it.
//!
//! Not supported, and refused by mounting read-only: TexFAT (two FATs), a
//! damaged main boot region (the
//! backup is used for reading), a missing or damaged up-case table or
//! allocation bitmap, and revisions other than 1.00. Directories with entries
//! that are not understood or damaged can be read but are not changed, and
//! files with unknown critical secondary entries cannot be opened.

mod dir;
mod disk;
mod volume;

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use syscall::error::*;

use self::dir::Dir;
use self::disk::*;
use self::volume::{Chain, Volume};
use crate::backend::*;
use crate::dev::Dev;

/// Directory entry slots kept in the cache before it is emptied.
const CACHE_SLOTS: usize = 1 << 19;

/// A directory by its first cluster, and where its own entry set is (None
/// for the root). A directory without clusters has id 0.
#[derive(Clone, Copy, Debug)]
struct DirRef {
    id: u32,
    owner: Option<(u32, usize)>,
    /// The directory, or one above it, has critical secondary entries this
    /// code does not know: per the spec its contents may be listed but not
    /// opened or changed.
    frozen: bool,
}

enum Found {
    Root,
    Entry { parent: DirRef, slot: usize },
}

struct OpenFile {
    refs: usize,
    chain: Chain,
    /// The chain is consistent with the allocation bitmap, so it may be
    /// changed.
    sound: bool,
}

pub struct ExFat {
    vol: Volume,
    up: Upcase,
    dirs: HashMap<u32, Dir>,
    /// Entry slots of the directories in `dirs`, roughly.
    cached: usize,
    cache_limit: usize,
    open: HashMap<Vec<u16>, OpenFile>,
    label: Option<String>,
    read_only: bool,
    /// Chains of the up-case table and the allocation bitmap.
    system: Vec<Chain>,
    /// Whether `check_allocations` has passed.
    checked: bool,
    /// VolumeDirty was already set at mount: keep it set at shutdown.
    was_dirty: bool,
}

impl ExFat {
    pub fn new(dev: Dev, read_only: bool) -> std::result::Result<Self, String> {
        let mut ro = read_only;
        let mut why_ro = Vec::new();

        let mut s0 = [0u8; 512];
        dev.read_at(0, &mut s0).map_err(|e| e.to_string())?;
        let shift = s0[108];
        if !(9..=12).contains(&shift) {
            return Err(format!("bad BytesPerSectorShift {shift}"));
        }
        let ss = 1usize << shift;
        let mut regions = vec![0u8; ss * 24];
        dev.read_at(0, &mut regions).map_err(|e| e.to_string())?;
        let (main, backup) = regions.split_at(ss * 12);
        let boot = if boot_region_valid(main, ss) {
            Boot::parse(main)?
        } else if boot_region_valid(backup, ss) {
            why_ro.push("main boot region is damaged, using the backup");
            Boot::parse(backup)?
        } else {
            return Err("boot region checksum mismatch".into());
        };
        if boot.sector_shift != u32::from(shift) {
            return Err("main and backup boot sectors disagree".into());
        }
        let heap_end = (u64::from(boot.heap_offset)
            + (u64::from(boot.cluster_count) << boot.cluster_shift))
            << boot.sector_shift;
        if heap_end > dev.size() {
            return Err("the volume is larger than the device".into());
        }
        if boot.volume_length << boot.sector_shift > dev.size() {
            why_ro.push("the volume is larger than the device");
        }
        if boot.fats != 1 {
            why_ro.push("TexFAT (two FATs) is not supported");
        }
        if boot.revision != 0x0100 {
            why_ro.push("unknown file system revision");
        }
        let was_dirty = boot.flags & VOLUME_DIRTY != 0;
        if was_dirty {
            log::warn!("exfat: the volume was not cleanly unmounted; it stays marked for fsck");
        }
        if boot.flags & MEDIA_FAILURE != 0 {
            why_ro.push("the volume has reported media failures");
        }
        if boot.flags & !(ACTIVE_FAT | VOLUME_DIRTY | MEDIA_FAILURE | CLEAR_TO_ZERO) != 0
            || (boot.fats == 1 && boot.flags & ACTIVE_FAT != 0)
        {
            why_ro.push("unknown volume flags");
        }
        let active = if boot.fats == 2 {
            (boot.flags & ACTIVE_FAT) as u8
        } else {
            0
        };

        let root_cluster = boot.root_cluster;
        let mut vol = Volume::new(dev, boot, false);
        let err = |e: Error| format!("cannot read the root directory: {e}");
        let chain = vol.load_open_chain(root_cluster).map_err(err)?;
        let mut raw = vec![0u8; (chain.clusters() * vol.cs) as usize];
        vol.read_chain(&chain, 0, &mut raw).map_err(err)?;
        let fallback = Upcase::fallback();
        let root = Dir::parse(chain, &raw, &fallback, true, "/");

        // Clusters that must be marked as allocated.
        let mut system = Vec::new();
        let up = match root.upcase {
            Some((sum, first, len)) if (2..=2 * 65536).contains(&len) => {
                let mut table = vec![0u8; len as usize];
                let chain = vol.load_chain(first, len.div_ceil(vol.cs), false);
                let read = chain.and_then(|c| {
                    vol.read_chain(&c, 0, &mut table)?;
                    system.push(c);
                    Ok(())
                });
                if read.is_ok() && table_checksum(&table) == sum {
                    Some(Upcase::from_table(&table))
                } else {
                    None
                }
            }
            _ => None,
        };
        let up = up.unwrap_or_else(|| {
            why_ro.push("the up-case table is missing or damaged");
            fallback
        });

        match root.bitmaps.iter().find(|b| b.0 & 1 == active) {
            Some(&(_, first, len)) => {
                if let Err(e) = vol.load_bitmap(first, len) {
                    log::error!("exfat: cannot load the allocation bitmap: {e}");
                    why_ro.push("the allocation bitmap is damaged");
                }
            }
            None => why_ro.push("there is no allocation bitmap"),
        }
        if !root.writable {
            why_ro.push("the root directory has entries that are not understood");
        }
        if root.bitmaps.len() != usize::from(vol.boot.fats) {
            why_ro.push("unexpected number of allocation bitmaps");
        }
        system.push(vol.bitmap_chain().clone());
        let loaded = vol.bitmap_chain().clusters() > 0;
        if loaded && !(system.iter().all(|c| vol.all_used(c)) && vol.all_used(&root.chain)) {
            why_ro.push("the allocation bitmap does not cover the system clusters");
        }

        if !why_ro.is_empty() {
            log::warn!("exfat: read-only: {}", why_ro.join("; "));
            ro = true;
        }
        let mut fs = Self {
            label: root.label.clone(),
            vol,
            up,
            dirs: HashMap::new(),
            cached: 0,
            cache_limit: CACHE_SLOTS,
            open: HashMap::new(),
            read_only: ro,
            system,
            checked: false,
            was_dirty,
        };
        if !ro {
            fs.vol.writable = true;
            // ClearToZero must be cleared before anything is modified.
            let flags = (fs.vol.boot.flags | VOLUME_DIRTY) & !CLEAR_TO_ZERO;
            fs.vol
                .write_flags(flags)
                .and_then(|_| fs.vol.flush())
                .map_err(|e| format!("cannot mark the volume in use: {e}"))?;
        }
        Ok(fs)
    }

    pub fn label(&self) -> Option<String> {
        self.label.clone()
    }

    fn writable(&self) -> Result<()> {
        if self.read_only || self.vol.poisoned {
            Err(Error::new(EROFS))
        } else {
            Ok(())
        }
    }

    fn key(&self, path: &str) -> Vec<u16> {
        self.up.key(path)
    }

    fn root(&self) -> DirRef {
        DirRef {
            id: self.vol.boot.root_cluster,
            owner: None,
            frozen: false,
        }
    }

    /// Empties the directory cache when it has grown too big. Only called
    /// at the start of an operation, so nothing refers into it.
    fn trim(&mut self) {
        if self.cached > self.cache_limit {
            self.dirs.clear();
            self.cached = 0;
        }
    }

    /// Loads a directory into the cache.
    fn ensure(&mut self, d: DirRef) -> Result<()> {
        if d.id == 0 || self.dirs.contains_key(&d.id) {
            return Ok(());
        }
        let (chain, size, what) = match d.owner {
            None => {
                let chain = self.vol.load_open_chain(d.id)?;
                let size = chain.clusters() * self.vol.cs;
                (chain, size, "/".to_string())
            }
            Some((parent, slot)) => {
                let node = self.node(parent, slot)?;
                let a = node.alloc();
                if a.size % self.vol.cs != 0 || a.size > MAX_DIR_SIZE || a.first != d.id {
                    log::error!("exfat: directory {:?} has a bad size", node.name);
                    return Err(Error::new(EIO));
                }
                let name = node.name.clone();
                let chain = self
                    .vol
                    .load_chain(a.first, a.size / self.vol.cs, a.contig)?;
                (
                    chain,
                    a.valid.min(a.size) / ENTRY as u64 * ENTRY as u64,
                    name,
                )
            }
        };
        let mut raw = vec![0u8; size as usize];
        self.vol.read_chain(&chain, 0, &mut raw)?;
        let full = chain.clusters() * self.vol.cs;
        let sound = self.vol.sound(&chain);
        let mut dir = Dir::parse(chain, &raw, &self.up, d.owner.is_none(), &what);
        if !sound && !self.read_only {
            log::warn!("exfat: {what}: clusters not marked as allocated; not changing it");
            dir.writable = false;
        }
        if size != full {
            // Entries past ValidDataLength are undefined.
            log::warn!("exfat: {what}: ValidDataLength is not DataLength; not changing it");
            dir.writable = false;
        }
        self.cached += dir.used.len();
        self.dirs.insert(d.id, dir);
        Ok(())
    }

    fn dir(&self, id: u32) -> Result<&Dir> {
        self.dirs.get(&id).ok_or(Error::new(EIO))
    }

    fn node(&self, parent: u32, slot: usize) -> Result<&Node> {
        self.dir(parent)?.nodes.get(&slot).ok_or(Error::new(EIO))
    }

    fn find(&mut self, path: &str) -> Result<Found> {
        if path.is_empty() {
            return Ok(Found::Root);
        }
        let mut cur = self.root();
        let mut comps = path.split('/').peekable();
        while let Some(comp) = comps.next() {
            self.ensure(cur)?;
            let key = self.up.key(comp);
            let slot = if cur.id == 0 {
                None
            } else {
                self.dir(cur.id)?.index.get(&key).copied()
            };
            let slot = slot.ok_or(Error::new(ENOENT))?;
            if comps.peek().is_none() {
                return Ok(Found::Entry { parent: cur, slot });
            }
            let node = self.node(cur.id, slot)?;
            if !node.is_dir() {
                return Err(Error::new(ENOTDIR));
            }
            cur = DirRef {
                id: node.alloc().first,
                owner: Some((cur.id, slot)),
                frozen: cur.frozen || !node.known,
            };
        }
        unreachable!()
    }

    fn find_dir(&mut self, path: &str) -> Result<DirRef> {
        let d = match self.find(path)? {
            Found::Root => self.root(),
            Found::Entry { parent, slot } => {
                let node = self.node(parent.id, slot)?;
                if !node.is_dir() {
                    return Err(Error::new(ENOTDIR));
                }
                DirRef {
                    id: node.alloc().first,
                    owner: Some((parent.id, slot)),
                    frozen: parent.frozen || !node.known,
                }
            }
        };
        self.ensure(d)?;
        Ok(d)
    }

    fn find_entry(&mut self, path: &str) -> Result<(DirRef, usize)> {
        match self.find(path)? {
            Found::Root => Err(Error::new(EBUSY)),
            Found::Entry { parent, slot } => Ok((parent, slot)),
        }
    }

    /// Fails unless the directory may be changed.
    fn dir_writable(&self, d: DirRef) -> Result<()> {
        if d.frozen || (d.id != 0 && !self.dir(d.id)?.writable) {
            log::warn!("exfat: refusing to change a directory that was not fully understood");
            return Err(Error::new(EIO));
        }
        Ok(())
    }

    fn chain_of(&self, a: Alloc) -> Result<Chain> {
        self.vol
            .load_chain(a.first, a.size.div_ceil(self.vol.cs), a.contig)
    }

    /// Rewrites a set after `f` changed it.
    fn update(&mut self, parent: u32, slot: usize, f: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        let mut raw = self.node(parent, slot)?.raw.clone();
        f(&mut raw);
        seal(&mut raw);
        let node = match Node::parse(slot, raw, &self.up) {
            Ok(node) => node,
            Err(msg) => return Err(self.vol.fault(&format!("built a bad entry set: {msg}"))),
        };
        let dir = self.dirs.get_mut(&parent).ok_or(Error::new(EIO))?;
        if dir.nodes.get(&slot).map(|o| (&o.key, o.count())) != Some((&node.key, node.count())) {
            return Err(self
                .vol
                .fault("entry set changed its name or size in place"));
        }
        self.vol
            .write_chain(&dir.chain, (slot * ENTRY) as u64, &node.raw)?;
        dir.remove(slot);
        dir.insert(node);
        Ok(())
    }

    /// Writes a new set into free slots.
    fn insert(&mut self, id: u32, slot: usize, raw: Vec<u8>) -> Result<()> {
        let node = match Node::parse(slot, raw, &self.up) {
            Ok(node) => node,
            Err(msg) => return Err(self.vol.fault(&format!("built a bad entry set: {msg}"))),
        };
        let count = node.count();
        let dir = self.dirs.get_mut(&id).ok_or(Error::new(EIO))?;
        if slot + count > dir.used.len() || dir.used[slot..slot + count].iter().any(|&u| u) {
            return Err(self.vol.fault("directory slots are not free"));
        }
        if dir.tail_dirty && slot + count > dir.end {
            let from = (dir.end * ENTRY) as u64;
            let len = (dir.used.len() * ENTRY) as u64 - from;
            self.vol.zero_chain(&dir.chain, from, len)?;
            dir.tail_dirty = false;
        }
        self.vol
            .write_chain(&dir.chain, (slot * ENTRY) as u64, &node.raw)?;
        dir.insert(node);
        Ok(())
    }

    /// Marks a set as deleted. Its clusters are left alone.
    fn delete(&mut self, id: u32, slot: usize) -> Result<Node> {
        let mut raw = self.node(id, slot)?.raw.clone();
        for e in raw.chunks_exact_mut(ENTRY) {
            e[0] &= !IN_USE;
        }
        let dir = self.dirs.get_mut(&id).ok_or(Error::new(EIO))?;
        self.vol
            .write_chain(&dir.chain, (slot * ENTRY) as u64, &raw)?;
        dir.remove(slot).ok_or(Error::new(EIO))
    }

    /// Finds room for `count` entries, growing the directory if needed.
    fn reserve(&mut self, d: DirRef, count: usize) -> Result<(DirRef, usize)> {
        let tail = if d.id == 0 {
            0
        } else {
            let dir = self.dir(d.id)?;
            if let Some(slot) = dir.find_free(count) {
                return Ok((d, slot));
            }
            dir.free_tail()
        };
        let bytes = ((count - tail) * ENTRY) as u64;
        let d = self.grow_dir(d, bytes.div_ceil(self.vol.cs))?;
        let slot = self.dir(d.id)?.find_free(count);
        let slot = slot.ok_or_else(|| self.vol.fault("no room after growing a directory"))?;
        Ok((d, slot))
    }

    /// Adds `add` zeroed clusters to a directory.
    fn grow_dir(&mut self, d: DirRef, add: u64) -> Result<DirRef> {
        let (mut chain, old) = match self.dirs.get(&d.id) {
            Some(dir) => (dir.chain.clone(), (dir.used.len() * ENTRY) as u64),
            None if d.id == 0 => (Chain::default(), 0),
            None => return Err(Error::new(EIO)),
        };
        let size = old + add * self.vol.cs;
        if size > MAX_DIR_SIZE {
            return Err(Error::new(ENOSPC));
        }
        if let Some((parent, _)) = d.owner {
            self.dir_writable(DirRef {
                id: parent,
                owner: None,
                frozen: d.frozen,
            })?;
        }
        self.vol.grow(&mut chain, add)?;
        self.vol.zero_chain(&chain, old, add * self.vol.cs)?;
        let id = chain.first();
        if let Some((parent, slot)) = d.owner {
            let a = Alloc {
                first: id,
                contig: chain.contig,
                valid: size,
                size,
            };
            self.update(parent, slot, |raw| set_alloc(raw, a))?;
        }
        if d.id == 0 {
            self.dirs.insert(id, Dir::empty(chain, size));
        } else {
            self.dirs.get_mut(&d.id).unwrap().grow(chain, size);
        }
        Ok(DirRef { id, ..d })
    }

    fn busy(&self, path: &str) -> Result<()> {
        let k = self.key(path);
        if k.is_empty()
            || self
                .open
                .keys()
                .any(|o| *o == k || (o.starts_with(&k) && o.get(k.len()) == Some(&u16::from(b'/'))))
        {
            return Err(Error::new(EBUSY));
        }
        Ok(())
    }

    /// Runs `f` with the chain of the open file `path`, opening it for the
    /// duration if no handle has it open.
    fn with_file<T>(
        &mut self,
        path: &str,
        f: impl FnOnce(&mut Self, DirRef, usize, &mut Chain) -> Result<T>,
    ) -> Result<T> {
        let k = self.key(path);
        let temporary = !self.open.contains_key(&k);
        if temporary {
            self.open(path)?;
        }
        let res = self.find_entry(path).and_then(|(parent, slot)| {
            if !self.open[&k].sound {
                log::warn!("exfat: {path}: clusters not marked as allocated; not changing it");
                return Err(Error::new(EIO));
            }
            let mut chain = std::mem::take(&mut self.open.get_mut(&k).unwrap().chain);
            let res = f(self, parent, slot, &mut chain);
            self.open.get_mut(&k).unwrap().chain = chain;
            res
        });
        if temporary {
            self.close(path);
        }
        res
    }

    fn write_at(
        &mut self,
        d: DirRef,
        slot: usize,
        chain: &mut Chain,
        off: u64,
        buf: &[u8],
    ) -> Result<usize> {
        self.dir_writable(d)?;
        let a = self.node(d.id, slot)?.alloc();
        let cs = self.vol.cs;
        let mut end = off.checked_add(buf.len() as u64).ok_or(Error::new(EFBIG))?;
        let have = chain.clusters();
        if end.div_ceil(cs) > have {
            // Write what fits.
            let room = (have + u64::from(self.vol.free)) * cs;
            end = end.min(room);
            if end <= off {
                return Err(Error::new(ENOSPC));
            }
            self.vol.grow(chain, end.div_ceil(cs) - have)?;
        }
        // Everything before ValidDataLength must have been written.
        if off > a.valid {
            self.vol.zero_chain(chain, a.valid, off - a.valid)?;
        }
        let n = (end - off) as usize;
        self.vol.write_chain(chain, off, &buf[..n])?;
        let a = Alloc {
            first: chain.first(),
            contig: chain.contig,
            valid: a.valid.max(end),
            size: a.size.max(end),
        };
        let now = now();
        self.update(d.id, slot, |raw| {
            set_alloc(raw, a);
            touch(raw, now);
        })?;
        Ok(n)
    }

    fn set_len(&mut self, d: DirRef, slot: usize, chain: &mut Chain, len: u64) -> Result<()> {
        self.dir_writable(d)?;
        let a = self.node(d.id, slot)?.alloc();
        if len == a.size {
            return Ok(());
        }
        let clusters = len.div_ceil(self.vol.cs);
        if clusters > chain.clusters() {
            self.vol.grow(chain, clusters - chain.clusters())?;
        } else {
            self.vol.shrink(chain, clusters)?;
        }
        // Growing leaves ValidDataLength alone: the new part reads as zeros.
        let a = Alloc {
            first: chain.first(),
            contig: chain.contig,
            valid: a.valid.min(len),
            size: len,
        };
        let now = now();
        self.update(d.id, slot, |raw| {
            set_alloc(raw, a);
            touch(raw, now);
        })
    }

    /// Deletes an entry and frees its clusters; for directories, which
    /// must be empty, also drops them from the cache.
    fn unlink(&mut self, d: DirRef, slot: usize) -> Result<()> {
        let prepared = self.prepare_unlink(d, slot)?;
        self.finish_unlink(d, slot, prepared)
    }

    /// Reads and checks everything `finish_unlink` needs, before anything
    /// is changed.
    fn prepare_unlink(&self, d: DirRef, slot: usize) -> Result<(Node, Vec<Chain>)> {
        let node = self.node(d.id, slot)?.clone();
        if !node.known {
            return Err(Error::new(EIO));
        }
        let mut chains = vec![self.chain_of(node.alloc())?];
        for &a in &node.extra {
            chains.push(self.chain_of(a)?);
        }
        if !chains.iter().all(|c| self.vol.sound(c)) {
            log::warn!(
                "exfat: {:?}: clusters not marked as allocated; not deleting it",
                node.name
            );
            return Err(Error::new(EIO));
        }
        Ok((node, chains))
    }

    fn finish_unlink(
        &mut self,
        d: DirRef,
        slot: usize,
        (node, chains): (Node, Vec<Chain>),
    ) -> Result<()> {
        self.delete(d.id, slot)?;
        for mut chain in chains {
            self.vol.shrink(&mut chain, 0)?;
        }
        if node.is_dir() {
            self.dirs.remove(&node.alloc().first);
        }
        Ok(())
    }

    /// Whether the directory with this entry has nothing in it.
    fn dir_empty(&mut self, parent: DirRef, slot: usize) -> Result<bool> {
        let node = self.node(parent.id, slot)?;
        let d = DirRef {
            id: node.alloc().first,
            owner: Some((parent.id, slot)),
            frozen: parent.frozen || !node.known,
        };
        self.ensure(d)?;
        Ok(d.id == 0 || self.dir(d.id)?.is_empty())
    }

    fn create_inner(&mut self, path: &str, is_dir: bool) -> Result<()> {
        let (parent, name) = split(path);
        let name16 = encode_name(name)?;
        let key = self.up.upcase(&name16);
        let d = self.find_dir(parent)?;
        if d.id != 0 && self.dir(d.id)?.index.contains_key(&key) {
            return Err(Error::new(EEXIST));
        }
        self.dir_writable(d)?;
        if is_dir && self.vol.free == 0 {
            return Err(Error::new(ENOSPC));
        }
        let (d, slot) = self.reserve(d, set_len(name16.len(), 0))?;
        let mut chain = Chain::default();
        let mut a = Alloc::default();
        if is_dir {
            self.vol.grow(&mut chain, 1)?;
            self.vol.zero_chain(&chain, 0, self.vol.cs)?;
            a = Alloc {
                first: chain.first(),
                contig: chain.contig,
                valid: self.vol.cs,
                size: self.vol.cs,
            };
        }
        let attr = if is_dir { ATTR_DIR } else { ATTR_ARCHIVE };
        let raw = new_set(&name16, &key, attr, a, now());
        self.insert(d.id, slot, raw)?;
        if is_dir {
            self.dirs.insert(a.first, Dir::empty(chain, a.size));
        }
        Ok(())
    }

    fn remove_inner(&mut self, path: &str, is_dir: bool) -> Result<()> {
        self.busy(path)?;
        let (d, slot) = self.find_entry(path)?;
        let node_dir = self.node(d.id, slot)?.is_dir();
        match (node_dir, is_dir) {
            (true, false) => return Err(Error::new(EISDIR)),
            (false, true) => return Err(Error::new(ENOTDIR)),
            _ => {}
        }
        self.dir_writable(d)?;
        if node_dir && !self.dir_empty(d, slot)? {
            return Err(Error::new(ENOTEMPTY));
        }
        self.unlink(d, slot)
    }

    fn rename_inner(&mut self, from: &str, to: &str, noreplace: bool) -> Result<()> {
        if from.is_empty() || to.is_empty() {
            return Err(Error::new(EBUSY));
        }
        self.busy(from)?;
        self.busy(to)?;
        let (kf, kt) = (self.key(from), self.key(to));
        if kt.len() > kf.len() && kt.starts_with(&kf) && kt[kf.len()] == u16::from(b'/') {
            return Err(Error::new(EINVAL));
        }
        let (sd, ss) = self.find_entry(from)?;
        let src = self.node(sd.id, ss)?.clone();
        if !src.known {
            return Err(Error::new(EIO));
        }
        let (tparent, tname) = split(to);
        let name16 = encode_name(tname)?;
        let tkey = self.up.upcase(&name16);
        let td = self.find_dir(tparent)?;
        self.dir_writable(sd)?;
        self.dir_writable(td)?;
        let raw = renamed_set(&src.raw, src.names_end, &name16, &tkey)?;

        if kf == kt {
            if from == to {
                return Ok(());
            }
            // Only the case changes: same directory, same entry. Names that
            // are equal up-cased have the same length, so the set keeps its
            // size and is rewritten in place.
            if raw.len() != src.raw.len() {
                return Err(self.vol.fault("case-only rename changed the set size"));
            }
            let dir = self.dirs.get_mut(&sd.id).ok_or(Error::new(EIO))?;
            let node = match Node::parse(ss, raw, &self.up) {
                Ok(node) => node,
                Err(msg) => return Err(self.vol.fault(&format!("built a bad entry set: {msg}"))),
            };
            self.vol
                .write_chain(&dir.chain, (ss * ENTRY) as u64, &node.raw)?;
            dir.remove(ss);
            dir.insert(node);
            return Ok(());
        }

        let target = if td.id == 0 {
            None
        } else {
            self.dir(td.id)?.index.get(&tkey).copied()
        };
        let mut replaced = None;
        if let Some(ts) = target {
            if noreplace {
                return Err(Error::new(EEXIST));
            }
            let dst = self.node(td.id, ts)?;
            if !dst.known {
                return Err(Error::new(EIO));
            }
            let dst_dir = dst.is_dir();
            replaced = Some(self.prepare_unlink(td, ts)?);
            match (src.is_dir(), dst_dir) {
                (true, true) => {
                    if !self.dir_empty(td, ts)? {
                        return Err(Error::new(ENOTEMPTY));
                    }
                }
                (true, false) => return Err(Error::new(ENOTDIR)),
                (false, true) => return Err(Error::new(EISDIR)),
                _ => {}
            }
        }
        // Make room first: growing the directory is the only step that can
        // fail for lack of space, and it changes nothing visible.
        let (td, slot) = self.reserve(td, raw.len() / ENTRY)?;
        if let (Some(ts), Some(prepared)) = (target, replaced) {
            self.finish_unlink(td, ts, prepared)?;
        }
        self.insert(td.id, slot, raw)?;
        self.delete(sd.id, ss)?;
        Ok(())
    }

    /// Runs a changing operation, refusing if the volume is read-only.
    fn change<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.writable()?;
        self.check_allocations()?;
        self.trim();
        f(self)
    }

    /// Before the first change after mounting: checks that every cluster
    /// used by a file or directory is marked in the allocation bitmap and
    /// that none is used twice. A volume can claim to be clean and still
    /// not be (camera firmware, other drivers), and allocating from a wrong
    /// bitmap would hand one file's clusters to another. On failure nothing
    /// is changed and the volume stays marked dirty so that fsck runs.
    fn check_allocations(&mut self) -> Result<()> {
        if self.checked {
            return Ok(());
        }
        match self.scan_allocations() {
            Ok(()) => {
                self.checked = true;
                Ok(())
            }
            Err(msg) => Err(self.vol.fault(&format!("inconsistent volume: {msg}"))),
        }
    }

    fn scan_allocations(&self) -> std::result::Result<(), String> {
        let vol = &self.vol;
        let mut seen = vec![0u8; (vol.boot.cluster_count as usize).div_ceil(8)];
        let mut claim = |chain: &Chain, what: &str| {
            for &(s, l) in chain.runs() {
                for c in s..s + l {
                    if !vol.is_cluster(c) || !vol.is_used(c) {
                        return Err(format!("{what}: cluster {c} is not marked as allocated"));
                    }
                    let i = (c - 2) as usize;
                    if seen[i / 8] & (1 << (i % 8)) != 0 {
                        return Err(format!("{what}: cluster {c} is used twice"));
                    }
                    seen[i / 8] |= 1 << (i % 8);
                }
            }
            Ok(())
        };
        for chain in &self.system {
            claim(chain, "system")?;
        }
        let root = vol
            .load_open_chain(vol.boot.root_cluster)
            .map_err(|e| format!("root directory: {e}"))?;
        let mut stack = vec![(root, String::new())];
        while let Some((chain, path)) = stack.pop() {
            claim(&chain, if path.is_empty() { "/" } else { &path })?;
            let mut raw = vec![0u8; (chain.clusters() * vol.cs) as usize];
            vol.read_chain(&chain, 0, &mut raw)
                .map_err(|e| format!("{path}/: {e}"))?;
            let dir = Dir::parse(chain, &raw, &self.up, path.is_empty(), &path);
            for node in dir.nodes.values() {
                let p = format!("{path}/{}", node.name);
                for &a in &node.extra {
                    let chain = self.chain_of(a).map_err(|e| format!("{p}: {e}"))?;
                    claim(&chain, &p)?;
                }
                let chain = self
                    .chain_of(node.alloc())
                    .map_err(|e| format!("{p}: {e}"))?;
                if node.is_dir() && chain.clusters() > 0 {
                    stack.push((chain, p));
                } else {
                    claim(&chain, &p)?;
                }
            }
        }
        Ok(())
    }
}

impl Backend for ExFat {
    fn read_only(&self) -> bool {
        self.read_only
    }

    fn stat(&mut self, path: &str) -> Result<Meta> {
        self.trim();
        let (parent, slot) = match self.find(path)? {
            Found::Root => {
                return Ok(Meta {
                    kind: Kind::Dir,
                    size: 0,
                    perm: 0o755,
                    uid: None,
                    gid: None,
                    ino: 1,
                    nlink: 2,
                    mtime: (0, 0),
                    atime: (0, 0),
                    ctime: (0, 0),
                })
            }
            Found::Entry { parent, slot } => (parent, slot),
        };
        let node = self.node(parent.id, slot)?;
        let dir = node.is_dir();
        let [ctime, mtime, atime] = node.times();
        Ok(Meta {
            kind: if dir { Kind::Dir } else { Kind::File },
            size: if dir { 0 } else { node.size },
            perm: match (dir, node.attr & ATTR_READ_ONLY != 0) {
                (true, _) => 0o755,
                (false, true) => 0o444,
                (false, false) => 0o644,
            },
            uid: None,
            gid: None,
            ino: self.inode(path),
            nlink: if dir { 2 } else { 1 },
            mtime,
            atime,
            ctime,
        })
    }

    fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        self.trim();
        let d = self.find_dir(path)?;
        if d.id == 0 {
            return Ok(Vec::new());
        }
        Ok(self
            .dir(d.id)?
            .nodes
            .values()
            .filter(|n| n.visible)
            .map(|n| Entry {
                name: n.name.clone(),
                kind: if n.is_dir() { Kind::Dir } else { Kind::File },
            })
            .collect())
    }

    fn open(&mut self, path: &str) -> Result<()> {
        let k = self.key(path);
        if let Some(of) = self.open.get_mut(&k) {
            of.refs += 1;
            return Ok(());
        }
        self.trim();
        let (parent, slot) = self.find_entry(path).map_err(|e| {
            if e.errno == EBUSY {
                Error::new(EISDIR)
            } else {
                e
            }
        })?;
        let node = self.node(parent.id, slot)?;
        if node.is_dir() {
            return Err(Error::new(EISDIR));
        }
        if !node.known || parent.frozen {
            log::warn!("exfat: {path} has entries this driver does not know");
            return Err(Error::new(EIO));
        }
        let chain = self.chain_of(node.alloc())?;
        let sound = !self.read_only && self.vol.sound(&chain);
        self.open.insert(
            k,
            OpenFile {
                refs: 1,
                chain,
                sound,
            },
        );
        Ok(())
    }

    fn close(&mut self, path: &str) {
        let k = self.key(path);
        if let Some(of) = self.open.get_mut(&k) {
            of.refs -= 1;
            if of.refs == 0 {
                self.open.remove(&k);
            }
        }
    }

    fn read(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let k = self.key(path);
        if !self.open.contains_key(&k) {
            return Err(Error::new(EBADF));
        }
        self.trim();
        let (parent, slot) = self.find_entry(path)?;
        let a = self.node(parent.id, slot)?.alloc();
        if offset >= a.size {
            return Ok(0);
        }
        let n = (a.size - offset).min(buf.len() as u64) as usize;
        let on_disk = a.valid.saturating_sub(offset).min(n as u64) as usize;
        let chain = &self.open[&k].chain;
        self.vol.read_chain(chain, offset, &mut buf[..on_disk])?;
        buf[on_disk..n].fill(0);
        Ok(n)
    }

    fn statvfs(&mut self) -> Result<VfsStats> {
        Ok(VfsStats {
            block_size: self.vol.cs as u32,
            blocks: u64::from(self.vol.boot.cluster_count),
            free: u64::from(self.vol.free),
        })
    }

    fn write(&mut self, path: &str, offset: u64, buf: &[u8]) -> Result<usize> {
        self.writable()?;
        self.check_allocations()?;
        if !self.open.contains_key(&self.key(path)) {
            return Err(Error::new(EBADF));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        self.trim();
        self.with_file(path, |fs, d, slot, chain| {
            fs.write_at(d, slot, chain, offset, buf)
        })
    }

    fn truncate(&mut self, path: &str, len: u64) -> Result<()> {
        self.change(|fs| fs.with_file(path, |fs, d, slot, chain| fs.set_len(d, slot, chain, len)))
    }

    fn create(&mut self, path: &str, dir: bool) -> Result<()> {
        if path.is_empty() {
            return Err(Error::new(EEXIST));
        }
        self.change(|fs| fs.create_inner(path, dir))
    }

    fn remove(&mut self, path: &str, dir: bool) -> Result<()> {
        self.change(|fs| fs.remove_inner(path, dir))
    }

    fn rename(&mut self, from: &str, to: &str, noreplace: bool) -> Result<()> {
        self.change(|fs| fs.rename_inner(from, to, noreplace))
    }

    fn flush(&mut self) -> Result<()> {
        if self.read_only {
            return Ok(());
        }
        self.vol.flush()
    }

    fn inode(&self, path: &str) -> u64 {
        path_inode(&String::from_utf16_lossy(&self.key(path)))
    }

    fn shutdown(&mut self) {
        self.open.clear();
        self.dirs.clear();
        if self.read_only {
            return;
        }
        if self.vol.poisoned {
            let _ = self.vol.flush();
            log::error!("exfat: errors occurred; the volume stays marked dirty");
            return;
        }
        // Write everything back before the volume is marked clean.
        let res = self
            .vol
            .write_percent()
            .and_then(|_| self.vol.flush())
            .and_then(|_| {
                if self.was_dirty {
                    Ok(())
                } else {
                    self.vol.write_flags(self.vol.boot.flags & !VOLUME_DIRTY)
                }
            })
            .and_then(|_| self.vol.flush());
        if let Err(err) = res {
            log::error!("exfat: unmount failed: {err}");
        }
        self.read_only = true;
    }
}
