//! Register model for the render node. No Redox services or GPU required.
#![allow(dead_code)]

#[path = "../../src/mali.rs"]
mod mali;
#[path = "../../src/render.rs"]
mod render;

mod hw {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Clone)]
    pub struct Mmio {
        words: Rc<RefCell<Vec<u32>>>,
        stale: Rc<Cell<bool>>,
        pub stuck_shader: bool,
        pub writes: Rc<RefCell<Vec<(usize, u32)>>>,
    }

    impl Mmio {
        pub fn t860() -> Self {
            let mut words = vec![0; 0x4000 / 4];
            for (off, word) in [
                (0x000, 0x08602000),
                (0x014, 0x2830),
                (0x018, 0xff),
                (0x01c, 7),
                (0x100, 15),
                (0x110, 1),
                (0x120, 1),
            ] {
                words[off / 4] = word;
            }
            Self {
                words: Rc::new(RefCell::new(words)),
                stale: Rc::default(),
                stuck_shader: false,
                writes: Rc::default(),
            }
        }

        pub fn invalidate(&self) {
            self.stale.set(true);
        }

        pub fn r32(&self, off: usize) -> u32 {
            assert!(!self.stale.get(), "read before wake");
            self.words.borrow()[off / 4]
        }

        pub fn w32(&self, off: usize, value: u32) {
            assert!(!self.stale.get(), "write before wake");
            self.writes.borrow_mut().push((off, value));
            let mut words = self.words.borrow_mut();
            words[off / 4] = value;
            match (off, value) {
                (0x024, _) => words[0x020 / 4] &= !value,
                (0x030, 1 | 2) => words[0x020 / 4] |= 1 << 8,
                (0x180, _) if self.stuck_shader => (),
                (0x180 | 0x190 | 0x1a0, _) => words[(off - 0x40) / 4] = value,
                _ => (),
            }
        }
    }
}

use hw::Mmio;
use mali::Mali;
use render::RenderGpu;

fn open(regs: Mmio) -> Result<Mali, String> {
    let mut gpu = Mali::new(regs);
    gpu.reset()?;
    Ok(gpu)
}

#[test]
fn same_generation_preserves_the_active_page_table() {
    let regs = Mmio::t860();
    let mut render = RenderGpu::start(open(regs.clone()).unwrap(), 17).unwrap();
    render.current_vm = Some(8);
    regs.writes.borrow_mut().clear();
    assert!(!render.restore(17, || panic!("unexpected reset")).unwrap());
    assert_eq!(render.current_vm, Some(8));
    assert!(regs.writes.borrow().is_empty());
}

#[test]
fn restore_replaces_the_mapping_and_restarts_the_counter_once() {
    let mut regs = Mmio::t860();
    let mut render = RenderGpu::start(open(regs.clone()).unwrap(), 0).unwrap();
    for generation in [1, 3, 4] {
        render.current_vm = Some(12);
        regs.invalidate();
        regs = Mmio::t860();
        assert!(render.restore(generation, || open(regs.clone())).unwrap());
        assert_eq!(render.generation, generation);
        assert_eq!(render.current_vm, None);
        let writes: Vec<_> = regs
            .writes
            .borrow()
            .iter()
            .copied()
            .filter(|&(off, _)| matches!(off, 0x030 | 0x180 | 0x190 | 0x1a0))
            .collect();
        assert_eq!(
            writes,
            [(0x030, 1), (0x1a0, 1), (0x180, 15), (0x190, 1), (0x030, 5)]
        );
        assert!(!render
            .restore(generation, || panic!("duplicate reset"))
            .unwrap());
    }
}

#[test]
fn failed_restore_does_not_acknowledge_the_generation() {
    let regs = Mmio::t860();
    let mut render = RenderGpu::start(open(regs.clone()).unwrap(), 1).unwrap();
    regs.invalidate();
    assert!(render.restore(2, || Err("domain timeout".into())).is_err());
    for field in [0, 0x14, 0x18, 0x1c, 0x100, 0x110, 0x120] {
        let other = Mmio::t860();
        other.w32(field, other.r32(field) ^ 1);
        assert!(render.restore(2, || open(other.clone())).is_err());
        assert_eq!(other.r32(0x1a0), 0);
        assert_eq!(render.generation, 1);
    }
    let mut stuck = Mmio::t860();
    stuck.stuck_shader = true;
    let result = render.restore(2, || open(stuck.clone())).unwrap_err();
    assert!(result.contains("shader cores"), "{result}");
    assert_eq!(render.generation, 1);
    assert_ne!(stuck.r32(0x030), 5);
    assert!(render.restore(2, || open(Mmio::t860())).unwrap());
}

#[test]
fn reject_a_missing_job_slot_or_core_before_exposing_the_device() {
    for field in [0, 0x18, 0x1c, 0x100, 0x110, 0x120] {
        let regs = Mmio::t860();
        regs.w32(field, 0);
        assert!(RenderGpu::start(open(regs.clone()).unwrap(), 0).is_err());
        assert_eq!(regs.r32(0x1a0), 0);
    }
}
