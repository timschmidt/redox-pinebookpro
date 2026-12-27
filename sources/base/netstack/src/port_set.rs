use std::collections::btree_map::{BTreeMap, Entry};
use std::collections::BTreeSet;

pub struct PortSet {
    from: u16,
    range: u16,
    next: u16,
    ports: BTreeMap<u16, usize>,
    /// Listening handles per port (TCP): a port that only connections
    /// hold can be listened on again (see add_listener).
    listeners: BTreeMap<u16, usize>,
    /// Ports whose holders all set SO_REUSEADDR (UDP): another socket
    /// that sets it can bind them too.
    reusable: BTreeSet<u16>,
}

impl PortSet {
    pub fn new(from: u16, to: u16) -> Option<PortSet> {
        if from > to {
            return None;
        }
        Some(PortSet {
            from,
            // The number of ports less one when the range is all of u16.
            range: (to - from).saturating_add(1),
            next: 0,
            ports: BTreeMap::new(),
            listeners: BTreeMap::new(),
            reusable: BTreeSet::new(),
        })
    }

    /// A free port of the range, starting after the last one given out.
    /// The set is keyed by port number, as claim_port, acquire_port and
    /// release_port expect (keying it by offset in the range, as before,
    /// meant released ports never came back: the range ran out after as
    /// many connections as it has ports).
    pub fn get_port(&mut self) -> Option<u16> {
        for _ in 0..self.range as u32 {
            let port = self.from.wrapping_add(self.next);
            self.next = if self.next + 1 >= self.range {
                0
            } else {
                self.next + 1
            };
            if let Entry::Vacant(entry) = self.ports.entry(port) {
                entry.insert(1);
                return Some(port);
            }
        }
        None
    }

    pub fn claim_port(&mut self, port: u16) -> bool {
        if let Entry::Vacant(entry) = self.ports.entry(port) {
            entry.insert(1);
            true
        } else {
            false
        }
    }

    /// claim_port, or, with `reuse` (SO_REUSEADDR), a share of a port whose
    /// holders all set it.
    pub fn claim_port_shared(&mut self, port: u16, reuse: bool) -> bool {
        match self.ports.entry(port) {
            Entry::Vacant(entry) => {
                entry.insert(1);
                if reuse {
                    self.reusable.insert(port);
                }
                true
            }
            Entry::Occupied(mut entry) if reuse && self.reusable.contains(&port) => {
                *entry.get_mut() += 1;
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Mark a port just given out as held by a socket with SO_REUSEADDR.
    pub fn set_reusable(&mut self, port: u16) {
        self.reusable.insert(port);
    }

    /// Whether some socket holds the port.
    pub fn is_claimed(&self, port: u16) -> bool {
        self.ports.contains_key(&port)
    }

    pub fn acquire_port(&mut self, port: u16) {
        *self.ports.entry(port).or_insert(0) += 1;
    }

    /// Whether a listening handle holds the port.
    pub fn has_listener(&self, port: u16) -> bool {
        self.listeners.contains_key(&port)
    }

    pub fn add_listener(&mut self, port: u16) {
        *self.listeners.entry(port).or_insert(0) += 1;
    }

    pub fn remove_listener(&mut self, port: u16) {
        if let Entry::Occupied(mut entry) = self.listeners.entry(port) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
            }
        }
    }

    pub fn release_port(&mut self, port: u16) {
        if let Entry::Occupied(mut entry) = self.ports.entry(port) {
            *entry.get_mut() -= 1;
            if *entry.get() == 0 {
                entry.remove();
                self.reusable.remove(&port);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PortSet;

    #[test]
    fn released_ports_come_back() {
        let mut set = PortSet::new(49_152, 49_155).unwrap();
        let ports: Vec<u16> = (0..4).map(|_| set.get_port().unwrap()).collect();
        assert_eq!(ports, [49_152, 49_153, 49_154, 49_155]);
        assert_eq!(set.get_port(), None);
        set.release_port(49_153);
        assert_eq!(set.get_port(), Some(49_153));
        // Many short-lived connections.
        for _ in 0..100_000 {
            set.release_port(49_154);
            assert_eq!(set.get_port(), Some(49_154));
        }
    }

    #[test]
    fn claimed_ports_are_skipped() {
        let mut set = PortSet::new(1, 3).unwrap();
        assert!(set.claim_port(1));
        assert_eq!(set.get_port(), Some(2));
        assert!(!set.claim_port(2));
        assert_eq!(set.get_port(), Some(3));
        assert_eq!(set.get_port(), None);
        // A port shared by accepted connections stays until the last goes.
        set.acquire_port(3);
        set.release_port(3);
        assert_eq!(set.get_port(), None);
        set.release_port(3);
        assert_eq!(set.get_port(), Some(3));
    }

    #[test]
    fn reusable_ports_are_shared() {
        let mut set = PortSet::new(1, 3).unwrap();
        assert!(set.claim_port_shared(5, true));
        assert!(set.claim_port_shared(5, true));
        assert!(!set.claim_port_shared(5, false));
        assert!(set.claim_port_shared(6, false));
        assert!(!set.claim_port_shared(6, true));
        set.release_port(5);
        set.release_port(5);
        assert!(set.claim_port_shared(5, false));
        assert!(!set.claim_port_shared(5, true));
    }

    #[test]
    fn whole_range() {
        let mut set = PortSet::new(1, 0xffff).unwrap();
        assert_eq!(set.get_port(), Some(1));
        assert_eq!(set.get_port(), Some(2));
    }
}
