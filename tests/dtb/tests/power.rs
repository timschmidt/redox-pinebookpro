//! Exercise the same unaligned parser as rk3399-powerd.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../../../sources/base/drivers/power/rk3399-powerd/src/dt.rs"]
mod dt;

mod common;
use common::compile_dtb;

const BASE: usize = 0xff3d0000;
const ADDR: u8 = 0x62;

fn battery_tree(properties: &str) -> Vec<u8> {
    let dts = r#"/dts-v1/;
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    spare { compatible = "simple-battery"; voltage-max-design-microvolt = <4200000>; };
    pack: battery { compatible = "simple-battery"; PROPERTIES };
    i2c@ff3d0000 {
        compatible = "rockchip,rk3399-i2c";
        reg = <0 0xff3d0000 0 0x1000>;
        #address-cells = <1>;
        #size-cells = <0>;
        cw2015@62 { compatible = "cellwise,cw2015"; reg = <0x62>; monitored-battery = <&pack>; };
    };
};"#
    .replace("PROPERTIES", properties);
    compile_dtb(&dts)
}

#[test]
fn linked_battery_on_the_right_bus() {
    let blob = battery_tree("voltage-max-design-microvolt = <4350000>;");
    let fdt = dt::Fdt::new_unaligned(&blob).unwrap();
    assert_eq!(dt::battery_max_design_uv(&fdt, BASE, ADDR), Some(4350000));
    assert_eq!(dt::battery_max_design_uv(&fdt, BASE, ADDR + 1), None);
    assert_eq!(dt::battery_max_design_uv(&fdt, BASE + 0x10000, ADDR), None);
}

#[test]
fn skip_disabled_or_unspecified_design_limits() {
    for props in [
        "",
        "voltage-max-design-microvolt = <0>;",
        "status = \"disabled\"; voltage-max-design-microvolt = <4200000>;",
    ] {
        let blob = battery_tree(props);
        let fdt = dt::Fdt::new_unaligned(&blob).unwrap();
        assert_eq!(dt::battery_max_design_uv(&fdt, BASE, ADDR), None);
    }
}

#[test]
fn sink_properties_are_bound_to_the_enabled_fusb302() {
    let port = r#"
        compatible = "usb-c-connector";
        power-role = "dual";
        op-sink-microwatt = <1000000>;
        sink-pdos = <0x040190fa>;
    "#;
    let tree = |body: &str| {
        let dts = format!(
            r#"/dts-v1/;
/ {{
    #address-cells = <2>;
    #size-cells = <2>;
    unrelated {{ {port} }};
    i2c@ff3d0000 {{
        compatible = "rockchip,rk3399-i2c";
        reg = <0 0xff3d0000 0 0x1000>;
        #address-cells = <1>;
        #size-cells = <0>;
        fusb30x@22 {{
            compatible = "fcs,fusb302";
            reg = <0x22>;
            {body}
        }};
    }};
}};"#
        );
        compile_dtb(&dts)
    };
    let data = tree(&format!("connector {{ {port} }};"));
    let fdt = dt::Fdt::new_unaligned(&data).unwrap();
    assert_eq!(
        dt::typec_sink(&fdt, BASE, 0x22),
        Some((0x040190fa, 1_000_000))
    );
    assert_eq!(dt::typec_sink(&fdt, BASE, ADDR), None);
    assert_eq!(dt::typec_sink(&fdt, BASE + 0x10000, 0x22), None);
    for body in [
        String::new(),
        format!("status = \"disabled\"; connector {{ {port} }};"),
        format!("connector {{ {port} status = \"disabled\"; }};"),
        format!("one {{ {port} }}; two {{ {port} }};"),
        format!("connector {{ {} }};", port.replace("dual", "source")),
        format!("connector {{ {} }};", port.replace("1000000", "1000000 0")),
        format!(
            "connector {{ {} }};",
            port.replace("0x040190fa", "0x040190fa 0")
        ),
    ] {
        let data = tree(&body);
        let fdt = dt::Fdt::new_unaligned(&data).unwrap();
        assert_eq!(dt::typec_sink(&fdt, BASE, 0x22), None, "{body}");
    }
}

#[test]
fn source_pdo_requires_the_switchable_board_rail() {
    let tree = r#"/dts-v1/;
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    gpio: gpio@ff730000 {
        compatible = "rockchip,gpio-bank";
        reg = <0 0xff730000 0 0x100>;
        gpio-controller;
        #gpio-cells = <2>;
    };
    rail: regulator {
        compatible = "regulator-fixed";
        enable-active-high;
        gpio = <&gpio 3 0>;
        regulator-min-microvolt = <5000000>;
        regulator-max-microvolt = <5000000>;
    };
    i2c@ff3d0000 {
        compatible = "rockchip,rk3399-i2c";
        reg = <0 0xff3d0000 0 0x1000>;
        #address-cells = <1>;
        #size-cells = <0>;
        fusb30x@22 {
            compatible = "fcs,fusb302";
            reg = <0x22>;
            vbus-supply = <&rail>;
            connector {
                compatible = "usb-c-connector";
                data-role = "host";
                power-role = "dual";
                source-pdos = <0x0401908c>;
            };
        };
    };
};"#;
    let source = |text: &str| {
        let data = compile_dtb(text);
        let fdt = dt::Fdt::new_unaligned(&data).unwrap();
        dt::typec_source(&fdt, BASE, 0x22)
    };
    assert_eq!(source(tree), Some(0x0401908c));
    for (key, value) in [
        ("ff730000", "ff720000"),
        ("enable-active-high;", ""),
        ("enable-active-high;", "enable-active-high; regulator-always-on;"),
        ("enable-active-high;", "enable-active-high; status = \"disabled\";"),
        ("5000000", "9000000"),
        ("&gpio 3 0", "&gpio 3 1"),
        ("&gpio 3 0", "&gpio 4 0"),
        ("<&rail>", "<&gpio>"),
        ("host", "device"),
        ("dual", "sink"),
        ("source-pdos =", "pd-disable; source-pdos ="),
        ("0x0401908c", "0x0401908c 0x0402d08c"),
        ("0x22", "0x23"),
    ] {
        assert_eq!(source(&tree.replace(key, value)), None, "{key} -> {value}");
    }
}

#[test]
fn pinned_board_power_limits() {
    let Some(path) = std::env::var_os("PBP_BOARD_DTB") else {
        return;
    };
    let data = std::fs::read(path).unwrap();
    let fdt = dt::Fdt::new_unaligned(&data).unwrap();
    assert_eq!(dt::typec_source(&fdt, BASE, 0x22), Some(0x0401908c));
    assert_eq!(
        dt::typec_sink(&fdt, BASE, 0x22),
        Some((0x040190fa, 1_000_000))
    );
    assert_eq!(dt::battery_max_design_uv(&fdt, BASE, 0x62), Some(4_350_000));
    let (path, spi) = dt::gpio_bank_irq(&fdt, 0xff72_0000).unwrap();
    assert!(path.ends_with("/0,14,4,0"));
    assert_eq!(spi, Some(46));
}

#[test]
fn gpio_wake_only_uses_a_direct_enabled_spi() {
    let dts = r#"/dts-v1/;
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    interrupt-parent = <&ic>;
    ic: interrupt-controller {
        compatible = "arm,gic-v3";
        interrupt-controller;
        #interrupt-cells = <3>;
        #address-cells = <0>;
    };
    gpio@ff720000 {
        compatible = "rockchip,gpio-bank";
        reg = <0 0xff720000 0 0x100>;
        interrupts = <0 14 4>;
        status = "okay";
    };
};"#;
    let route = |s: &str| {
        let blob = compile_dtb(s);
        let fdt = dt::Fdt::new_unaligned(&blob).unwrap();
        dt::gpio_bank_irq(&fdt, 0xff72_0000)
    };
    assert_eq!(route(dts).unwrap().1, Some(46));
    for changed in [
        dts.replace("0 14 4", "1 14 4"),
        dts.replace("0 14 4", "0 988 4"),
        dts.replace("arm,gic-v3", "vendor,other"),
    ] {
        assert_eq!(route(&changed).unwrap().1, None);
    }
    assert!(route(&dts.replace("okay", "disabled")).is_none());
}

#[test]
fn displayport_needs_enabled_controller_usb_pair_and_correct_reset_provider() {
    let tree = r#"/dts-v1/;
/ {
    #address-cells = <2>;
    #size-cells = <2>;
    compatible = "pine64,pinebook-pro", "rockchip,rk3399";
    cru: clock-controller@ff760000 {
        compatible = "rockchip,rk3399-cru"; reg = <0 0xff760000 0 0x1000>;
        #clock-cells = <1>; #reset-cells = <1>;
    };
    grf: syscon@ff770000 { compatible = "rockchip,rk3399-grf"; reg = <0 0xff770000 0 0x10000>; };
    power-management@ff310000 {
        compatible = "rockchip,rk3399-pmu"; reg = <0 0xff310000 0 0x1000>;
        power: power-controller { #power-domain-cells = <1>; };
    };
    phy@ff7c0000 {
        reg = <0 0xff7c0000 0 0x40000>;
        pair: dp-port { #phy-cells = <0>; };
    };
    dp@fec00000 {
        status = "okay";
        compatible = "rockchip,rk3399-cdn-dp"; reg = <0 0xfec00000 0 0x100000>;
        clocks = <&cru 114 &cru 373 &cru 161 &cru 367>;
        assigned-clocks = <&cru 114>; assigned-clock-rates = <100000000>;
        resets = <&cru 259 &cru 328 &cru 330 &cru 253>;
        power-domains = <&power 21>; phys = <&pair>; rockchip,grf = <&grf>;
    };
};"#;
    let enabled = |source: &str| {
        let bytes = compile_dtb(source);
        dt::pinebook_dptx(&dt::Fdt::new_unaligned(&bytes).unwrap())
    };
    assert!(enabled(tree));
    for (key, value) in [
        ("okay", "disabled"),
        ("&cru 328", "&cru 332"),
        ("&cru 330", "&grf 330"),
        ("&power 21", "&power 20"),
        ("100000000", "24000000"),
        ("<&pair>", "<&grf>"),
        ("0xfec00000", "0xff800000"),
    ] {
        assert!(!enabled(&tree.replace(key, value)), "{key} -> {value}");
    }
    if let Some(path) = std::env::var_os("PBP_DP_DTB") {
        let bytes = std::fs::read(path).unwrap();
        assert!(dt::pinebook_dptx(&dt::Fdt::new_unaligned(&bytes).unwrap()));
    }
}
