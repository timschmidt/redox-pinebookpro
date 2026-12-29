//! ACPI 6.5 section 6.2.13, PCI interrupt routing for root-bus endpoints.
//! The PCI client makes this call after pcid starts serving requests, so
//! AML methods can use PCI configuration operation regions.

use std::str::FromStr;

use acpi::aml::namespace::AmlName;
use acpi::aml::object::Object;
use acpi::aml::pci_routing::{PciRoutingTable, Pin};
use acpi::aml::{AmlError, Interpreter};
use common::pci_irq::PciIrq;

use super::{AcpiContext, AmlEvalError, AmlPhysMemHandler};

type Aml = Interpreter<AmlPhysMemHandler>;

fn child(scope: &AmlName, name: &str) -> Result<AmlName, AmlError> {
    AmlName::from_str(name)?.resolve(scope)
}

fn root_number(aml: &Aml, scope: &AmlName, name: &str) -> Result<u64, AmlError> {
    match aml
        .evaluate_if_present(child(scope, name)?, vec![])?
        .as_deref()
    {
        None => Ok(0),
        Some(Object::Integer(n)) => Ok(*n),
        _ => Err(AmlError::PrtInvalidAddress),
    }
}

fn root_matches(aml: &Aml, scope: &AmlName, q: PciIrq) -> Result<bool, AmlError> {
    let hid = aml.evaluate(child(scope, "_HID")?, vec![])?;
    // PNP0A03 (PCI) or PNP0A08 (PCI Express), string or EISA ID.
    let pci = match &*hid {
        Object::Integer(0x030a_d041 | 0x080a_d041) => true,
        Object::String(s) => s == "PNP0A03" || s == "PNP0A08",
        _ => false,
    };
    Ok(pci
        && root_number(aml, scope, "_SEG")? == u64::from(q.segment)
        && root_number(aml, scope, "_BBN")? == u64::from(q.bus))
}

fn lookup(aml: &Aml, q: PciIrq) -> Result<u32, AmlError> {
    let pin = match q.pin {
        1 => Pin::IntA,
        2 => Pin::IntB,
        3 => Pin::IntC,
        4 => Pin::IntD,
        _ => return Err(AmlError::PrtInvalidPin),
    };
    let mut candidates = Vec::new();
    // Drop the namespace lock before evaluating any AML.
    aml.namespace.lock().traverse(|name, level| {
        if level.values.keys().any(|seg| seg.as_str() == "_PRT") {
            candidates.push(name.clone());
        }
        Ok(true)
    })?;
    let mut roots = candidates
        .iter()
        .filter(|scope| root_matches(aml, scope, q).unwrap_or(false));
    let root = roots.next().ok_or(AmlError::PrtNoEntry)?;
    if roots.next().is_some() {
        return Err(AmlError::PrtInvalidAddress);
    }
    let table = PciRoutingTable::from_prt_path(child(root, "_PRT")?, aml)?;
    Ok(table
        .route(q.device.into(), q.function.into(), pin, aml)?
        .irq)
}

impl AcpiContext {
    pub(crate) fn pci_irq(
        &self,
        pci_fd: Option<&libredox::Fd>,
        q: PciIrq,
    ) -> Result<u32, AmlEvalError> {
        let symbols = self.aml_symbols.read();
        let aml = symbols.aml_context(pci_fd)?;
        aml.acquire_global_lock(16)?;
        let result = lookup(aml, q);
        aml.release_global_lock()?;
        Ok(result?)
    }
}
