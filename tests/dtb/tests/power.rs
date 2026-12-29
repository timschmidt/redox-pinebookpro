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
