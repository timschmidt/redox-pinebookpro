//! Import the unaligned DT parser used by pcid, without any MMIO code.
type FdtParser<'a> = (
    fdt::parsing::unaligned::UnalignedParser<'a>,
    fdt::parsing::Panic,
);
type Fdt<'a> = fdt::Fdt<'a, FdtParser<'a>>;

#[path = "../../../sources/base/drivers/pcid/src/cfg_access/rockchip/board.rs"]
mod board;

#[test]
fn pinned_pcie_configuration() {
    let Some(path) = std::env::var_os("PBP_BOARD_DTB") else {
        return;
    };
    let bytes = std::fs::read(path).unwrap();
    let dt = Fdt::new_unaligned(&bytes).unwrap();
    let cfg = board::parse(&dt).unwrap().unwrap();
    assert_eq!((cfg.axi, cfg.apb), (0xf800_0000, 0xfd00_0000));
    assert_eq!((cfg.gpio, cfg.perst_pin), (0xff78_0000, 28));
    assert_eq!(cfg.reset_level(u32::MAX, false), 0xefff_ffff);
    assert_eq!(cfg.reset_level(0, true), 1 << 28);
    assert_eq!((cfg.lanes, cfg.gen2, cfg.no_l0s), (4, false, true));
    assert_eq!((cfg.legacy_spi, cfg.scan_delay_ms), (50, 1000));
    assert_ne!(cfg.gic_phandle, 0);
}

mod common;

const DTS: &str = r#"/dts-v1/;
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    interrupt-parent = <&gic>;
    gic: interrupt-controller {
        compatible = "arm,gic-v3";
        interrupt-controller;
        #interrupt-cells = <4>;
        #address-cells = <0>;
    };
    gpio2: gpio@ff780000 {
        compatible = "rockchip,gpio-bank";
        reg = <0 0xff780000 0 0x100>;
        gpio-controller;
        #gpio-cells = <2>;
    };
    pcie@f8000000 {
        compatible = "rockchip,rk3399-pcie";
        #address-cells = <3>;
        #size-cells = <2>;
        reg = <0 0xfd000000 0 0x1000000 0 0xf8000000 0 0x2000000>;
        reg-names = "apb-base", "axi-base";
        ranges = <0x82000000 0 0xfa000000 0 0xfa000000 0 0x1e00000>;
        bus-range = <0 31>;
        ep-gpios = <&gpio2 28 0>;
        num-lanes = <4>;
        max-link-speed = <1>;
        interrupts = <0 49 4 0 0 50 4 0>;
        interrupt-names = "sys", "legacy";
        status = "okay";
    };
};
"#;

fn config(text: &str) -> std::io::Result<Option<board::Config>> {
    let data = common::compile_dtb(text);
    let dt = Fdt::new_unaligned(&data).unwrap();
    board::parse(&dt)
}

fn rejects(cases: &[(&str, &str)]) {
    for &(old, bad) in cases {
        assert!(DTS.contains(old));
        assert!(config(&DTS.replace(old, bad)).is_err(), "{bad}");
    }
}

#[test]
fn reversed_register_order_and_inverted_reset() {
    let cfg = config(&DTS.replace("&gpio2 28 0", "&gpio2 3 1"))
        .unwrap()
        .unwrap();
    assert_eq!((cfg.axi, cfg.apb), (0xf800_0000, 0xfd00_0000));
    assert_eq!(cfg.reset_level(0x80, false), 0x88);
    assert_eq!(cfg.reset_level(0x88, true), 0x80);
    assert!(config(&DTS.replace("okay", "disabled")).unwrap().is_none());
}

#[test]
fn reset_must_use_a_valid_gpio() {
    rejects(&[
        ("&gpio2 28 0", "&gpio2 32 0"),
        ("&gpio2 28 0", "&gpio2 28"),
        ("&gpio2 28 0", "&gpio2 28 2"),
        ("&gpio2 28 0", "&gic 28 0"),
        ("0xff780000", "0xff770000"),
        ("#gpio-cells = <2>", "#gpio-cells = <1>"),
        (
            "gpio-controller;",
            "gpio-controller; status = \"disabled\";",
        ),
    ]);
}

#[test]
fn reject_unsupported_mappings_and_lane_counts() {
    rejects(&[
        ("0x2000000>", "0x1000000>"),
        ("0xfd000000", "0xfe000000"),
        ("0x1e00000>", "0x100000>"),
        ("0xfa000000 0 0xfa000000", "0xfa000000 0 0xfb000000"),
        ("<0 31>", "<2 31>"),
        ("num-lanes = <4>", "num-lanes = <3>"),
        ("max-link-speed = <1>", "max-link-speed = <3>"),
    ]);
}

#[test]
fn preserve_legacy_spi_across_gic_bindings() {
    let three = DTS
        .replace("#interrupt-cells = <4>", "#interrupt-cells = <3>")
        .replace("0 49 4 0 0 50 4 0", "0 49 4 0 50 4");
    assert_eq!(config(&three).unwrap().unwrap().legacy_spi, 50);
    assert_eq!(config(DTS).unwrap().unwrap().legacy_spi, 50);
    rejects(&[
        ("0 50 4 0>", "1 50 4 0>"),
        ("0 50 4 0>", "0 50 4 1>"),
        ("0 50 4 0>", "0 50 8 0>"),
        ("0 50 4 0>", "0 50 4>"),
        ("#interrupt-cells = <4>", "#interrupt-cells = <0>"),
    ]);
}
