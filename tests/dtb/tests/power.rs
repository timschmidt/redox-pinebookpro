//! Exercise the same unaligned parser as rk3399-powerd.
#![allow(dead_code)]
extern crate self as log;
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }

#[allow(unused_imports)]
#[path = "../../../sources/base/drivers/power/rk3399-powerd/src/dt.rs"]
mod dt;

use std::io::Write;
use std::process::{Command, Stdio};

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

fn compile_dtb(dts: &str) -> Vec<u8> {
    let mut child = Command::new("dtc")
        .args(["-q", "-I", "dts", "-O", "dtb"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(dts.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    out.stdout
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
fn pinned_board_power_limits() {
    let Some(path) = std::env::var_os("PBP_BOARD_DTB") else {
        return;
    };
    let data = std::fs::read(path).unwrap();
    let fdt = dt::Fdt::new_unaligned(&data).unwrap();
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
