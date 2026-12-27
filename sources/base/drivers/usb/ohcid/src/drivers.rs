//! Class driver selection, using the same `drivers.toml` format (and files) as xhcid.

use std::collections::BTreeMap;
use std::fs;

use log::{debug, warn};
use serde::Deserialize;
use xhcid_interface::IfDesc;

/// xhcid's driver table, used when no configuration file can be read.
const BUILTIN: &str = include_str!("../../xhcid/drivers.toml");

#[derive(Deserialize)]
pub struct DriverConfig {
    pub name: String,
    pub class: u8,
    /// Negative values (or values above 255) mean "any subclass".
    pub subclass: i16,
    pub protocol: Option<u8>,
    pub ids: Option<BTreeMap<String, Vec<u16>>>,
    pub command: Vec<String>,
}

#[derive(Deserialize, Default)]
pub struct DriversConfig {
    pub drivers: Vec<DriverConfig>,
}

impl DriversConfig {
    /// Reads `/usr/lib/xhcid.d/*` and `/etc/xhcid.d/*` like xhcid does.
    pub fn load() -> Self {
        let mut config = DriversConfig::default();
        match config::config("xhcid") {
            Ok(files) => {
                for file in files {
                    let parsed = fs::read_to_string(&file)
                        .map_err(|err| err.to_string())
                        .and_then(|s| toml::from_str::<DriversConfig>(&s).map_err(|e| e.to_string()));
                    match parsed {
                        Ok(c) => {
                            debug!("loaded {} driver entries from {}", c.drivers.len(), file.display());
                            config.drivers.extend(c.drivers);
                        }
                        Err(err) => warn!("failed to load driver config {}: {}", file.display(), err),
                    }
                }
            }
            Err(err) => warn!("failed to read driver config directories: {}", err),
        }
        if config.drivers.is_empty() {
            warn!("no USB class driver configuration found, using built-in table");
            config = toml::from_str(BUILTIN).expect("built-in drivers.toml is invalid");
        }
        config
    }

    pub fn find(&self, vendor: u16, product: u16, ifdesc: &IfDesc) -> Option<&DriverConfig> {
        self.drivers.iter().find(|driver| {
            if let Some(ids) = &driver.ids {
                let found = ids.iter().any(|(v, devices)| {
                    u16::from_str_radix(v.trim_start_matches("0x"), 16).ok() == Some(vendor)
                        && devices.contains(&product)
                });
                if !found {
                    return false;
                }
            }
            driver.class == ifdesc.class
                && u8::try_from(driver.subclass)
                    .map(|s| s == ifdesc.sub_class)
                    .unwrap_or(true)
                && driver.protocol.map(|p| p == ifdesc.protocol).unwrap_or(true)
        })
    }
}
