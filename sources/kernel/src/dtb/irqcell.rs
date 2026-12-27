/// Device-tree interrupt specifiers. The fourth GICv3 cell is a PPI affinity
/// partition phandle; zero means there is no partition restriction.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IrqCell {
    L1(u32),
    L2(u32, u32),
    L3(u32, u32, u32),
    L4(u32, u32, u32, u32),
}

impl IrqCell {
    pub(super) fn from_cells(mut cells: impl Iterator<Item = u32>) -> Option<Self> {
        match (
            cells.next(),
            cells.next(),
            cells.next(),
            cells.next(),
            cells.next(),
        ) {
            (Some(a), None, None, None, None) => Some(Self::L1(a)),
            (Some(a), Some(b), None, None, None) => Some(Self::L2(a, b)),
            (Some(a), Some(b), Some(c), None, None) => Some(Self::L3(a, b, c)),
            (Some(a), Some(b), Some(c), Some(d), None) => Some(Self::L4(a, b, c, d)),
            _ => None,
        }
    }

    /// A three-cell GIC binding, or a GICv3 binding without a PPI partition.
    /// Partitioned PPIs require CPU affinity handling that is not implemented.
    pub(crate) fn gic_v3(self) -> Option<(u32, u32, u32)> {
        match self {
            Self::L3(kind, irq, flags) | Self::L4(kind, irq, flags, 0) => Some((kind, irq, flags)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IrqCell;

    #[test]
    fn accepts_rk3399_uart_and_timer_four_cell_specifiers() {
        let uart = IrqCell::from_cells([0, 100, 4, 0].into_iter()).unwrap();
        let timer = IrqCell::from_cells([1, 11, 8, 0].into_iter()).unwrap();
        assert_eq!(uart.gic_v3(), Some((0, 100, 4)));
        assert_eq!(timer.gic_v3(), Some((1, 11, 8)));
    }

    #[test]
    fn preserves_legacy_specifiers_and_rejects_invalid_lengths() {
        assert_eq!(IrqCell::from_cells([7].into_iter()), Some(IrqCell::L1(7)));
        assert_eq!(
            IrqCell::from_cells([7, 4].into_iter()),
            Some(IrqCell::L2(7, 4))
        );
        assert_eq!(
            IrqCell::from_cells([0, 100, 4].into_iter())
                .unwrap()
                .gic_v3(),
            Some((0, 100, 4))
        );
        assert_eq!(IrqCell::from_cells([].into_iter()), None);
        assert_eq!(IrqCell::from_cells([0, 100, 4, 0, 0].into_iter()), None);
    }

    #[test]
    fn rejects_partitioned_ppi_instead_of_discarding_affinity() {
        assert_eq!(IrqCell::L4(1, 11, 8, 42).gic_v3(), None);
    }
}
