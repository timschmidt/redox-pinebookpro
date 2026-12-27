use std::error::Error;

mod acpi;
mod devicetree;
mod legacy;

pub use self::acpi::AcpiBackend;
pub use self::devicetree::DeviceTreeBackend;
pub use self::legacy::LegacyBackend;

pub trait Backend {
    fn new() -> Result<Self, Box<dyn Error>>
    where
        Self: Sized;
    /// Whether pcid can access a PCI configuration space on this system.
    fn has_pci(&self) -> bool {
        true
    }

    fn probe(&mut self) -> Result<(), Box<dyn Error>>;
}
