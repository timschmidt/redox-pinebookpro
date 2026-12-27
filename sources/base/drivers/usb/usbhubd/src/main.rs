use std::{env, thread, time};

use xhcid_interface::{
    plain, usb, ConfigureEndpointsReq, DevDesc, DeviceReqData, PortId, PortReqRecipient, PortReqTy,
    XhciClientHandle,
};

fn main() {
    common::init();
    let mut args = env::args().skip(1);

    const USAGE: &str = "usbhubd <scheme> <port> <interface>";

    let scheme = args.next().expect(USAGE);
    let port_id = args
        .next()
        .expect(USAGE)
        .parse::<PortId>()
        .expect("Expected port ID");
    let interface_num = args
        .next()
        .expect(USAGE)
        .parse::<u8>()
        .expect("Expected integer as input of interface");

    log::info!(
        "USB HUB driver spawned with scheme `{}`, port {}, interface {}",
        scheme,
        port_id,
        interface_num
    );

    let name = format!("{}_{}_{}_hub", scheme, port_id, interface_num);
    common::setup_logging(
        "usb",
        "device",
        &name,
        common::output_level(),
        common::file_level(),
    );

    let handle =
        XhciClientHandle::new(scheme.clone(), port_id).expect("Failed to open XhciClientHandle");
    let desc: DevDesc = handle
        .get_standard_descs()
        .expect("Failed to get standard descriptors");

    let (conf_desc, _if_desc) = desc
        .config_descs
        .iter()
        .find_map(|conf_desc| {
            let if_desc = conf_desc.interface_descs.iter().find_map(|if_desc| {
                if if_desc.number == interface_num {
                    Some(if_desc.clone())
                } else {
                    None
                }
            })?;
            Some((conf_desc.clone(), if_desc))
        })
        .expect("Failed to find suitable configuration");

    // Read hub descriptor
    let (ports, usb_3) = if desc.major_version() >= 3 {
        // USB 3.0 hubs
        let mut hub_desc = usb::HubDescriptorV3::default();
        handle
            .device_request(
                PortReqTy::Class,
                PortReqRecipient::Device,
                usb::SetupReq::GetDescriptor as u8,
                u16::from(usb::HubDescriptorV3::DESCRIPTOR_KIND) << 8,
                0,
                DeviceReqData::In(unsafe { plain::as_mut_bytes(&mut hub_desc) }),
            )
            .expect("Failed to read hub descriptor");
        (hub_desc.ports, true)
    } else {
        // USB 2.0 and earlier hubs
        let mut hub_desc = usb::HubDescriptorV2::default();
        handle
            .device_request(
                PortReqTy::Class,
                PortReqRecipient::Device,
                usb::SetupReq::GetDescriptor as u8,
                u16::from(usb::HubDescriptorV2::DESCRIPTOR_KIND) << 8,
                0,
                DeviceReqData::In(unsafe { plain::as_mut_bytes(&mut hub_desc) }),
            )
            .expect("Failed to read hub descriptor");
        (hub_desc.ports, false)
    };

    // Configure as hub device
    handle
        .configure_endpoints(&ConfigureEndpointsReq {
            config_desc: conf_desc.configuration_value,
            interface_desc: None, //TODO: stalls on USB 3 hub: Some(interface_num),
            alternate_setting: None, //TODO: stalls on USB 3 hub: Some(if_desc.alternate_setting),
            hub_ports: Some(ports),
        })
        .expect("Failed to configure endpoints after reading hub descriptor");

    if usb_3 {
        handle
            .device_request(
                PortReqTy::Class,
                PortReqRecipient::Device,
                0x0c, // SET_HUB_DEPTH
                port_id.hub_depth().into(),
                0,
                DeviceReqData::NoData,
            )
            .expect("Failed to set hub depth");
    }

    let port_status = |port: u8| -> usb::HubPortStatus {
        let mut buf = [0u8; 4];
        handle
            .device_request(
                PortReqTy::Class,
                PortReqRecipient::Other,
                usb::SetupReq::GetStatus as u8,
                0,
                u16::from(port),
                DeviceReqData::In(&mut buf),
            )
            .expect("Failed to retrieve port status");
        let raw = u32::from_le_bytes(buf);
        if usb_3 {
            usb::HubPortStatus::V3(usb::HubPortStatusV3::from_bits_retain(raw))
        } else {
            usb::HubPortStatus::V2(usb::HubPortStatusV2::from_bits_retain(raw))
        }
    };
    let port_feature = |set: bool, feature: usb::HubPortFeature, port: u8| {
        let req = if set {
            usb::SetupReq::SetFeature
        } else {
            usb::SetupReq::ClearFeature
        };
        handle.device_request(
            PortReqTy::Class,
            PortReqRecipient::Other,
            req as u8,
            feature as u16,
            u16::from(port),
            DeviceReqData::NoData,
        )
    };

    /// Attempts to enumerate a device before giving up until it is unplugged.
    const MAX_ATTACH_ATTEMPTS: u8 = 3;
    /// Reset recovery time (USB 2.0 7.1.7.5, TRSTRCY) plus some margin.
    const RESET_RECOVERY: time::Duration = time::Duration::from_millis(20);

    struct PortState {
        port_id: PortId,
        port_sts: usb::HubPortStatus,
        handle: XhciClientHandle,
        attached: bool,
        failures: u8,
    }

    impl PortState {
        fn attach(&mut self) -> bool {
            if !self.attached {
                match self.handle.attach() {
                    Ok(()) => self.attached = true,
                    Err(err) => {
                        self.failures += 1;
                        log::warn!(
                            "port {}: attach attempt {} failed: {err}",
                            self.port_id,
                            self.failures
                        );
                        if self.failures >= MAX_ATTACH_ATTEMPTS {
                            log::error!(
                                "port {}: giving up until the device is unplugged",
                                self.port_id
                            );
                        }
                    }
                }
            }
            self.attached
        }

        fn detach(&mut self) {
            if self.attached {
                if let Err(err) = self.handle.detach() {
                    log::warn!("port {}: detach failed: {err}", self.port_id);
                }
                self.attached = false;
            }
        }
    }

    let mut states = Vec::new();
    for port in 1..=ports {
        let child_port_id = port_id.child(port).expect("Cannot get child port ID");
        states.push(PortState {
            port_id: child_port_id,
            port_sts: if usb_3 {
                usb::HubPortStatus::V3(usb::HubPortStatusV3::default())
            } else {
                usb::HubPortStatus::V2(usb::HubPortStatusV2::default())
            },
            handle: XhciClientHandle::new(scheme.clone(), child_port_id)
                .expect("Failed to open XhciClientHandle"),
            attached: false,
            failures: 0,
        });
    }

    // Ports are enumerated one at a time: a port is reset, and its device
    // gets its address, before the next port is reset. Two devices in the
    // default state would both answer requests to address 0.
    loop {
        for port in 1..=ports {
            let port_idx: usize = port.checked_sub(1).unwrap().into();
            let state = states.get_mut(port_idx).unwrap();

            let mut port_sts = port_status(port);
            if state.port_sts != port_sts {
                state.port_sts = port_sts;
                log::info!("port {} status {:X?}", port, port_sts);
            }

            // Ensure port is powered on
            if !port_sts.is_powered() {
                log::info!("power on port {port}");
                port_feature(true, usb::HubPortFeature::PortPower, port)
                    .expect("Failed to set port power");
                state.detach();
                continue;
            }

            if port_sts.connect_changed() {
                let _ = port_feature(false, usb::HubPortFeature::CPortConnection, port);
                // A new device may have replaced the old one.
                state.detach();
                state.failures = 0;
            }

            // Ignore disconnected port
            if !port_sts.is_connected() {
                state.detach();
                state.failures = 0;
                continue;
            }

            if state.attached {
                if !port_sts.is_enabled() {
                    // The hub disabled the port after an error.
                    log::warn!("port {port} was disabled");
                    state.detach();
                }
                continue;
            }

            if state.failures >= MAX_ATTACH_ATTEMPTS || port_sts.is_resetting() {
                continue;
            }

            // Reset the port, unless a USB 3 port is already enabled, and
            // wait for the reset to finish.
            if !port_sts.is_enabled() || state.failures > 0 {
                log::info!("reset port {port}");
                port_feature(true, usb::HubPortFeature::PortReset, port)
                    .expect("Failed to reset port");
                for _ in 0..50 {
                    thread::sleep(time::Duration::from_millis(10));
                    port_sts = port_status(port);
                    if !port_sts.is_resetting() {
                        break;
                    }
                }
                let _ = port_feature(false, usb::HubPortFeature::CPortReset, port);
                if state.port_sts != port_sts {
                    state.port_sts = port_sts;
                    log::info!("port {} status {:X?}", port, port_sts);
                }
                if !port_sts.is_connected() {
                    continue;
                }
                if !port_sts.is_enabled() || port_sts.is_resetting() {
                    state.failures += 1;
                    log::warn!("port {port}: not enabled after reset");
                    continue;
                }
            }
            thread::sleep(RESET_RECOVERY);
            state.attach();
        }

        //TODO: use interrupts or poll faster?
        thread::sleep(time::Duration::new(1, 0));
    }

    //TODO: read interrupt port for changes
}
