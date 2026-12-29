use std::collections::BTreeMap;
use std::convert::TryFrom;
use std::process;

use log::{debug, info, trace};
use serde::Deserialize;
use syscall::error::{Error, Result, EBADF, EBADMSG, EIO};

use crate::xhci::{PortId, Xhci};

#[derive(Deserialize)]
pub(in crate::xhci) struct DriverConfig {
    name: String,
    class: u8,
    subclass: i16, // The subclass may be meaningless for some drivers, hence negative values (and values above 255) mean "undefined".
    protocol: Option<u8>,
    ids: Option<BTreeMap<String, Vec<u16>>>,
    command: Vec<String>,
}
impl DriverConfig {
    fn subclass(&self) -> Option<u8> {
        u8::try_from(self.subclass).ok()
    }
}
#[derive(Deserialize)]
pub(in crate::xhci) struct DriversConfig {
    pub(in crate::xhci) drivers: Vec<DriverConfig>,
}

impl DriversConfig {
    /// The first driver for an interface of the device `vendor`:`product`.
    fn find(&self, vendor: u16, product: u16, ifdesc: &crate::driver_interface::IfDesc) -> Option<&DriverConfig> {
        self.drivers.iter().find(|driver| {
            if let Some(ref ids) = driver.ids {
                let device_found = ids.iter().any(|(v, devices)| {
                    i64::from_str_radix(v.trim_start_matches("0x"), 16)
                        .is_ok_and(|v| v as u16 == vendor)
                        && devices.contains(&product)
                });
                if !device_found {
                    return false;
                }
            }
            driver.class == ifdesc.class
                && driver.subclass().is_none_or(|subclass| subclass == ifdesc.sub_class)
                && driver.protocol.is_none_or(|protocol| protocol == ifdesc.protocol)
        })
    }
}

impl<const N: usize> Xhci<N> {
    pub(super) fn spawn_drivers(&self, port: PortId) -> Result<()> {
        // TODO: There should probably be a way to select alternate interfaces, and not just the
        // first one.
        // TODO: Now that there are some good error crates, I don't think errno.h error codes are
        // suitable here.

        let ps = self.port_states.get(&port).unwrap();
        trace!("Spawning driver on port: {}", port);

        let dev_desc = ps.dev_desc.as_ref().ok_or_else(|| {
            log::warn!("Missing device descriptor");
            Error::new(EBADF)
        })?;
        // The first configuration with an interface some driver handles:
        // devices such as USB Ethernet adapters put a vendor-specific
        // function first and a standard class (CDC ECM) in a later one.
        let config_desc = dev_desc
            .config_descs
            .iter()
            .find(|conf| {
                conf.interface_descs.iter().any(|i| {
                    i.alternate_setting == 0
                        && self.drivers_config.find(dev_desc.vendor, dev_desc.product, i).is_some()
                })
            })
            .or_else(|| dev_desc.config_descs.first())
            .ok_or_else(|| {
                log::warn!("Missing config descriptor");
                Error::new(EBADF)
            })?;

        trace!("Got config and device descriptors on port {}", port);

        for ifdesc in config_desc.interface_descs.iter() {
            //TODO: support alternate settings
            // This is difficult because the device driver must know which alternate
            // to use, but if alternates can have different classes, then a different
            // device driver may be required for each alternate. For now, we will use
            // only the default alternate setting (0)
            if ifdesc.alternate_setting != 0 {
                debug!(
                    "ignoring port {} iface {} alternate {} class {}.{} proto {}",
                    port,
                    ifdesc.number,
                    ifdesc.alternate_setting,
                    ifdesc.class,
                    ifdesc.sub_class,
                    ifdesc.protocol
                );
                continue;
            }

            if let Some(driver) = self.drivers_config.find(dev_desc.vendor, dev_desc.product, ifdesc) {
                info!(
                    "Loading subdriver \"{}\" for port {} iface {} alternate {} class {}.{} proto {}",
                    driver.name,
                    port,
                    ifdesc.number,
                    ifdesc.alternate_setting,
                    ifdesc.class,
                    ifdesc.sub_class,
                    ifdesc.protocol,
                );
                let (command, args) = driver.command.split_first().ok_or(Error::new(EBADMSG))?;

                let command = if command.starts_with('/') {
                    command.to_owned()
                } else {
                    "/usr/lib/drivers/".to_owned() + command
                };
                let process = process::Command::new(&command)
                    .args(
                        args.into_iter()
                            .map(|arg| {
                                arg.replace("$SCHEME", &self.scheme_name)
                                    .replace("$PORT", &format!("{}", port))
                                    .replace("$IF_NUM", &format!("{}", ifdesc.number))
                                    .replace("$IF_PROTO", &format!("{}", ifdesc.protocol))
                            })
                            .collect::<Vec<_>>(),
                    )
                    .stdin(process::Stdio::null())
                    .spawn()
                    .map_err(|err| {
                        log::error!("cannot start {command} on port {port}: {err}");
                        Error::new(err.raw_os_error().unwrap_or(EIO))
                    })?;
                self.drivers.alter(port, |children_opt| {
                    let mut children = children_opt.unwrap_or_else(|| Vec::new());
                    children.push(process);
                    Some(children)
                });
            } else {
                debug!(
                    "No driver for port {} iface {} alternate {} class {}.{} proto {}",
                    port,
                    ifdesc.number,
                    ifdesc.alternate_setting,
                    ifdesc.class,
                    ifdesc.sub_class,
                    ifdesc.protocol,
                );
            }
        }

        Ok(())
    }
}
