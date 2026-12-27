//! A directory as parsed into memory: which entry slots are in use, and the
//! file entry sets by slot and by up-cased name.

use std::collections::{BTreeMap, HashMap};

use super::disk::*;
use super::volume::Chain;

pub struct Dir {
    pub chain: Chain,
    /// Whether each 32-byte entry slot is in use.
    pub used: Vec<bool>,
    /// Slots from here on have never been used (the end-of-directory region).
    pub end: usize,
    /// Every slot below this one is in use.
    low: usize,
    pub nodes: BTreeMap<usize, Node>,
    pub index: HashMap<Vec<u16>, usize>,
    /// False if something in the directory was not understood; it is then
    /// not changed.
    pub writable: bool,
    /// The end-of-directory region holds stray non-zero bytes, which must
    /// be cleared before the region is used.
    pub tail_dirty: bool,
    /// Root directory only.
    pub label: Option<String>,
    pub bitmaps: Vec<(u8, u32, u64)>,
    pub upcase: Option<(u32, u32, u64)>,
}

impl Dir {
    pub fn empty(chain: Chain, size: u64) -> Self {
        Self {
            chain,
            used: vec![false; (size / ENTRY as u64) as usize],
            end: 0,
            low: 0,
            nodes: BTreeMap::new(),
            index: HashMap::new(),
            writable: true,
            tail_dirty: false,
            label: None,
            bitmaps: Vec::new(),
            upcase: None,
        }
    }

    /// Parses the contents of a directory. `what` names it in messages.
    pub fn parse(chain: Chain, raw: &[u8], up: &Upcase, root: bool, what: &str) -> Self {
        let mut dir = Self::empty(chain, raw.len() as u64);
        let n = dir.used.len();
        let entry = |i: usize| &raw[i * ENTRY..(i + 1) * ENTRY];
        let corrupt = |dir: &mut Dir, msg: String| {
            log::warn!("exfat: {what}: {msg}; the directory will not be changed");
            dir.writable = false;
        };
        let mut i = 0;
        dir.end = n;
        while i < n {
            let e = entry(i);
            let t = e[0];
            if t == 0 {
                dir.end = i;
                dir.tail_dirty = raw[i * ENTRY..].iter().any(|&b| b != 0);
                break;
            }
            if t & IN_USE == 0 {
                i += 1;
                continue;
            }
            dir.used[i] = true;
            match t {
                TYPE_BITMAP if root => {
                    dir.bitmaps.push((e[1], le32(e, 20), le64(e, 24)));
                    i += 1;
                }
                TYPE_UPCASE if root => {
                    dir.upcase = Some((le32(e, 4), le32(e, 20), le64(e, 24)));
                    i += 1;
                }
                TYPE_LABEL if root => {
                    let len = usize::from(e[1]).min(11);
                    let units: Vec<u16> = (0..len).map(|k| le16(e, 2 + 2 * k)).collect();
                    let label = String::from_utf16_lossy(&units);
                    let label = label.trim();
                    dir.label = (!label.is_empty()).then(|| label.to_string());
                    i += 1;
                }
                TYPE_FILE => {
                    let sc = usize::from(e[1]);
                    let whole = i + 1 + sc <= n
                        && sc >= 2
                        && (1..=sc)
                            .all(|k| entry(i + k)[0] & (IN_USE | SECONDARY) == IN_USE | SECONDARY);
                    if !whole {
                        corrupt(&mut dir, format!("malformed entry set at entry {i}"));
                        i += 1;
                        continue;
                    }
                    let set = raw[i * ENTRY..(i + 1 + sc) * ENTRY].to_vec();
                    match Node::parse(i, set, up) {
                        Ok(node) => {
                            if node.visible && dir.index.contains_key(&node.key) {
                                corrupt(&mut dir, format!("duplicate name {:?}", node.name));
                            }
                            dir.insert(node);
                        }
                        Err(msg) => {
                            corrupt(&mut dir, format!("entry set at entry {i}: {msg}"));
                            dir.used[i..i + 1 + sc].fill(true);
                        }
                    }
                    i += 1 + sc;
                }
                t if t & SECONDARY != 0 => {
                    corrupt(
                        &mut dir,
                        format!("stray secondary entry {t:#x} at entry {i}"),
                    );
                    i += 1;
                }
                t if t & BENIGN != 0 => {
                    // Volume GUID, TexFAT padding or anything else that may
                    // be skipped together with its secondary entries.
                    let sc = usize::from(e[1]);
                    let whole = i + 1 + sc <= n
                        && (1..=sc)
                            .all(|k| entry(i + k)[0] & (IN_USE | SECONDARY) == IN_USE | SECONDARY);
                    if !whole {
                        corrupt(&mut dir, format!("malformed entry {t:#x} at entry {i}"));
                        i += 1;
                        continue;
                    }
                    dir.used[i..i + 1 + sc].fill(true);
                    i += 1 + sc;
                }
                t => {
                    corrupt(
                        &mut dir,
                        format!("unknown critical entry {t:#x} at entry {i}"),
                    );
                    i += 1;
                }
            }
        }
        dir.low = dir.used.iter().position(|&u| !u).unwrap_or(n);
        dir
    }

    /// Adds a parsed set, marking its slots used.
    pub fn insert(&mut self, node: Node) {
        let (slot, count) = (node.slot, node.count());
        self.used[slot..slot + count].fill(true);
        self.end = self.end.max(slot + count);
        if self.low >= slot && self.low < slot + count {
            self.low = slot + count;
            while self.low < self.used.len() && self.used[self.low] {
                self.low += 1;
            }
        }
        if node.visible {
            self.index.entry(node.key.clone()).or_insert(slot);
        }
        self.nodes.insert(slot, node);
    }

    pub fn remove(&mut self, slot: usize) -> Option<Node> {
        let node = self.nodes.remove(&slot)?;
        self.used[slot..slot + node.count()].fill(false);
        self.low = self.low.min(slot);
        if self.index.get(&node.key) == Some(&slot) {
            self.index.remove(&node.key);
        }
        Some(node)
    }

    /// First run of `count` free slots. Taking the first one never leaves
    /// end-of-directory entries in front of the new set.
    pub fn find_free(&self, count: usize) -> Option<usize> {
        let mut run = 0;
        for i in self.low..self.used.len() {
            if self.used[i] {
                run = 0;
            } else {
                run += 1;
                if run == count {
                    return Some(i + 1 - count);
                }
            }
        }
        None
    }

    /// Number of free slots at the very end.
    pub fn free_tail(&self) -> usize {
        self.used.iter().rev().take_while(|&&u| !u).count()
    }

    pub fn grow(&mut self, chain: Chain, size: u64) {
        self.chain = chain;
        self.used.resize((size / ENTRY as u64) as usize, false);
    }

    pub fn is_empty(&self) -> bool {
        !self.used.iter().any(|&u| u)
    }
}
