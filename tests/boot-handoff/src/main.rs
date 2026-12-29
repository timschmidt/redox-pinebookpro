#[allow(dead_code)]
#[path = "../../../sources/bootloader/src/os/uefi/arch/aarch64/handoff_console.rs"]
mod handoff_console;

#[test]
fn missing_or_non_board_descriptor_disables_markers() {
    assert!(handoff_console::HandoffConsole::from_dtb(&[]).is_none());
    assert!(
        handoff_console::HandoffConsole::from_dtb(include_bytes!(
            "../../../sources/kernel/src/dtb/testdata/interrupts.dtb"
        ))
        .is_none()
    );
}

fn main() {
    let path = std::env::args().nth(1).expect("expected board DTB path");
    let bytes = std::fs::read(path).expect("read board DTB");
    assert!(handoff_console::HandoffConsole::from_dtb(&bytes).is_some());
    assert!(handoff_console::HandoffConsole::from_dtb(&bytes[..40]).is_none());
    println!("Boot handoff: Pinebook Pro UART2 detected; truncated DTB rejected");
}
