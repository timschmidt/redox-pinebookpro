use std::cell::RefCell;
use std::rc::Rc;

use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::storage::PacketMetadata;
use smoltcp::time::Instant;
use smoltcp::wire::{IpAddress, IpProtocol, Ipv4Address, Ipv4Packet, UdpPacket};

use self::route_table::RouteTable;
use crate::link::loopback::LOOPBACK_DEVICE;
use crate::link::DeviceList;
use crate::scheme::Smolnetd;

pub mod route_table;

pub type PacketBuffer = smoltcp::storage::PacketBuffer<'static, ()>;

/// The device a DHCP client is configuring, if one is running. All
/// adapters share one IP interface, so without this a DHCP request for one
/// adapter would go out of every adapter and the reply from another
/// network could configure the wrong one. Set through netcfg
/// (`ifaces/<name>/dhcp`).
pub type DhcpDevice = Rc<RefCell<Option<Rc<str>>>>;

const DHCP_SERVER_PORT: u16 = 67;
const DHCP_CLIENT_PORT: u16 = 68;

/// The UDP (source, destination) ports of an IPv4 packet.
fn udp_ports(packet: &[u8]) -> Option<(u16, u16)> {
    let packet = Ipv4Packet::new_checked(packet).ok()?;
    if packet.next_header() != IpProtocol::Udp {
        return None;
    }
    let udp = UdpPacket::new_checked(packet.payload()).ok()?;
    Some((udp.src_port(), udp.dst_port()))
}

pub struct Router {
    rx_buffer: PacketBuffer,
    tx_buffer: PacketBuffer,
    devices: Rc<RefCell<DeviceList>>,
    route_table: Rc<RefCell<RouteTable>>,
    dhcp_device: DhcpDevice,
}

impl Router {
    pub fn new(
        devices: Rc<RefCell<DeviceList>>,
        route_table: Rc<RefCell<RouteTable>>,
        dhcp_device: DhcpDevice,
    ) -> Self {
        let rx_buffer = PacketBuffer::new(
            vec![PacketMetadata::EMPTY; Smolnetd::SOCKET_BUFFER_SIZE],
            vec![0u8; Router::MTU * Smolnetd::SOCKET_BUFFER_SIZE],
        );
        let tx_buffer = PacketBuffer::new(
            vec![PacketMetadata::EMPTY; Smolnetd::SOCKET_BUFFER_SIZE],
            vec![0u8; Router::MTU * Smolnetd::SOCKET_BUFFER_SIZE],
        );
        Self {
            rx_buffer,
            tx_buffer,
            devices,
            route_table,
            dhcp_device,
        }
    }

    /// The largest IP packet: what an Ethernet frame carries.
    pub const MTU: usize = 1500;

    pub fn can_recv(&self) -> bool {
        let mut can_recv = false;
        for dev in self.devices.borrow().iter() {
            can_recv |= dev.can_recv();
        }
        can_recv
    }

    pub fn poll(&mut self, now: Instant) {
        let dhcp_device = self.dhcp_device.borrow().clone();
        for dev in self.devices.borrow_mut().iter_mut() {
            if self.rx_buffer.is_full() {
                break;
            }
            // DHCP replies are only wanted from the network being configured.
            let drop_dhcp_replies = dhcp_device.as_ref().is_some_and(|d| d != dev.name());

            loop {
                if self.rx_buffer.is_full() {
                    break;
                }

                let Some(buf) = dev.recv(now) else {
                    break;
                };

                if drop_dhcp_replies && udp_ports(buf) == Some((DHCP_SERVER_PORT, DHCP_CLIENT_PORT))
                {
                    continue;
                }

                self.rx_buffer
                    .enqueue(buf.len(), ())
                    .expect("We checked if it was full")
                    .copy_from_slice(buf);
            }
        }
    }

    pub fn dispatch(&mut self, now: Instant) {
        while let Ok(((), packet)) = self.tx_buffer.dequeue() {
            if let Ok(mut packet) = smoltcp::wire::Ipv4Packet::new_checked(packet) {
                let dst_addr = IpAddress::Ipv4(packet.dst_addr());
                let dhcp_device = self.dhcp_device.borrow().clone();
                let dhcp_request =
                    udp_ports(packet.as_ref()) == Some((DHCP_CLIENT_PORT, DHCP_SERVER_PORT));
                if let (true, true, Some(dev_name)) =
                    (packet.dst_addr().is_broadcast(), dhcp_request, dhcp_device)
                {
                    // Only out of the adapter being configured, and from
                    // 0.0.0.0 (RFC 2131: a client without a lease). The
                    // socket may have picked another adapter's address.
                    if !packet.src_addr().is_unspecified() {
                        packet.set_src_addr(Ipv4Address::UNSPECIFIED);
                        // The UDP checksum covers the source address;
                        // zero means "none" for UDP over IPv4.
                        UdpPacket::new_unchecked(packet.payload_mut()).set_checksum(0);
                        packet.fill_checksum();
                    }
                    let buf = packet.into_inner();
                    if let Some(dev) = self.devices.borrow_mut().get_mut(&dev_name) {
                        dev.send(dst_addr, buf, now);
                    }
                } else if packet.dst_addr().is_broadcast() {
                    let buf = packet.into_inner();
                    for dev in self.devices.borrow_mut().iter_mut() {
                        dev.send(dst_addr, buf, now)
                    }
                } else if self.route_table.borrow().is_host_addr(&dst_addr) {
                    // As on Linux, a packet to an address of this host (its
                    // LAN address too) goes through the loopback device, and
                    // keeps its source address: rewriting it would also
                    // break the UDP or TCP checksum, which covers it.
                    let mut devices = self.devices.borrow_mut();
                    if let Some(dev) = devices.get_mut(LOOPBACK_DEVICE) {
                        dev.send(dst_addr, packet.into_inner(), now);
                    }
                } else {
                    let route_table = self.route_table.borrow();
                    let Some(rule) = route_table.lookup_rule(&dst_addr) else {
                        warn!("No route found for destination: {}", dst_addr);
                        continue;
                    };

                    let next_hop = match rule.via {
                        Some(via) => via,
                        None => dst_addr,
                    };

                    let mut devices = self.devices.borrow_mut();
                    let Some(dev) = devices.get_mut(&rule.dev) else {
                        warn!("Device {} not found", rule.dev);
                        // TODO: Remove route if device doesn't exist anymore ?
                        continue;
                    };

                    let IpAddress::Ipv4(src) = rule.src;
                    if src != packet.src_addr() {
                        packet.set_src_addr(src);
                        packet.fill_checksum()
                    }

                    dev.send(next_hop, packet.into_inner(), now);
                }
            }
        }
    }
}

impl Device for Router {
    type RxToken<'a> = RxToken<'a>;

    type TxToken<'a> = TxToken<'a>;

    fn receive(
        &mut self,
        _timestamp: smoltcp::time::Instant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        if self.rx_buffer.is_empty() || self.tx_buffer.is_full() {
            None
        } else {
            Some((
                RxToken {
                    rx_buffer: &mut self.rx_buffer,
                },
                TxToken {
                    tx_buffer: &mut self.tx_buffer,
                },
            ))
        }
    }

    fn transmit(&mut self, _timestamp: smoltcp::time::Instant) -> Option<Self::TxToken<'_>> {
        if self.tx_buffer.is_full() {
            None
        } else {
            Some(TxToken {
                tx_buffer: &mut self.tx_buffer,
            })
        }
    }

    fn capabilities(&self) -> smoltcp::phy::DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = Router::MTU;
        caps.max_burst_size = Some(Smolnetd::SOCKET_BUFFER_SIZE);
        caps
    }
}

pub struct TxToken<'a> {
    tx_buffer: &'a mut PacketBuffer,
}

impl smoltcp::phy::TxToken for TxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        f(self
            .tx_buffer
            .enqueue(len, ())
            .expect("This was checked before creating the TxToken"))
    }
}

pub struct RxToken<'a> {
    rx_buffer: &'a mut PacketBuffer,
}

impl<'a> smoltcp::phy::RxToken for RxToken<'a> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        let ((), buf) = self
            .rx_buffer
            .dequeue()
            .expect("This was checked before creating the RxToken");

        f(buf)
    }
}
