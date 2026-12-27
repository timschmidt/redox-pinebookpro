use std::fmt::Display;
use std::rc::Rc;

use smoltcp::wire::{IpAddress, IpCidr};

#[derive(Debug)]
pub struct Rule {
    pub filter: IpCidr,
    pub via: Option<IpAddress>,
    pub dev: Rc<str>,
    pub src: IpAddress,
}

impl Rule {
    pub fn new(filter: IpCidr, via: Option<IpAddress>, dev: Rc<str>, src: IpAddress) -> Self {
        Self {
            filter,
            via,
            dev,
            src,
        }
    }
}

impl Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.filter.prefix_len() == 0 {
            write!(f, "default")?;
        } else {
            write!(f, "{} ", self.filter)?;
        }

        if let Some(via) = self.via {
            write!(f, " via {}", via)?;
        }

        write!(f, " dev {}", self.dev)?;
        write!(f, " src {}", self.src)?;

        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct RouteTable {
    rules: Vec<Rule>,
}

impl RouteTable {
    pub fn lookup_rule(&self, dst: &IpAddress) -> Option<&Rule> {
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.filter.contains_addr(dst))
    }

    pub fn lookup_src_addr(&self, dst: &IpAddress) -> Option<IpAddress> {
        Some(self.lookup_rule(dst)?.src)
    }

    /// Whether `addr` is a unicast address of this host: a loopback
    /// address or the address of an interface.
    pub fn is_host_addr(&self, addr: &IpAddress) -> bool {
        matches!(addr, IpAddress::Ipv4(v4) if v4.is_loopback())
            || (!addr.is_unspecified() && self.rules.iter().any(|rule| rule.src == *addr))
    }

    /// Whether a socket may bind to `addr`: the unspecified address, a
    /// loopback or multicast address, an address of an interface (the
    /// source of some route), or the broadcast address of an interface's
    /// subnet (as on Linux).
    pub fn is_bindable(&self, addr: &IpAddress) -> bool {
        addr.is_unspecified()
            || matches!(addr, IpAddress::Ipv4(v4) if v4.is_loopback())
            || addr.is_multicast()
            || self.rules.iter().any(|rule| {
                rule.src == *addr
                    || match (rule.filter, addr) {
                        (IpCidr::Ipv4(net), IpAddress::Ipv4(v4)) => {
                            net.prefix_len() > 0
                                && net.contains_addr(&match rule.src {
                                    IpAddress::Ipv4(src) => src,
                                    #[allow(unreachable_patterns)]
                                    _ => return false,
                                })
                                && net.broadcast() == Some(*v4)
                        }
                        #[allow(unreachable_patterns)]
                        _ => false,
                    }
            })
    }

    /// Rules are kept sorted by prefix length and looked up from the end,
    /// so the longest prefix wins. Among rules with the same prefix (two
    /// default routes, one per adapter) the newest wins: it goes after the
    /// others. A rule for the same destination on the same device replaces
    /// the old one.
    pub fn insert_rule(&mut self, new_rule: Rule) {
        self.rules
            .retain(|rule| !(rule.filter == new_rule.filter && rule.dev == new_rule.dev));
        let prefix_len = new_rule.filter.prefix_len();
        let i = self
            .rules
            .partition_point(|rule| rule.filter.prefix_len() <= prefix_len);
        self.rules.insert(i, new_rule);
    }

    /// Removes every rule going through the device.
    pub fn remove_dev(&mut self, dev: &str) {
        self.rules.retain(|rule| rule.dev.as_ref() != dev);
    }

    /// The default route in use, if any.
    pub fn default_rule(&self) -> Option<&Rule> {
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.filter.prefix_len() == 0)
    }

    pub fn remove_rule(&mut self, filter: IpCidr) {
        self.rules.retain(|rule| rule.filter != filter);
    }

    pub fn change_src(&mut self, old_src: IpAddress, new_src: IpAddress) {
        for rule in self.rules.iter_mut().filter(|rule| rule.src == old_src) {
            rule.src = new_src;
        }
    }
}

impl Display for RouteTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for rule in self.rules.iter() {
            writeln!(f, "{}", rule)?;
        }

        Ok(())
    }
}
