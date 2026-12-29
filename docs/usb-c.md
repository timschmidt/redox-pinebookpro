# Pinebook Pro USB-C

The port uses I²C4 at 0xff3d0000, FUSB302 at address 0x22 and a 5 V
output switch on GPIO1_A3. The [board device tree](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts#L678-L698)
specifies a dual-role receptacle, a 5 V 2.5 A sink PDO, 1 W operating
sink power and a 5 V 1.4 A source PDO. The OS leaves battery charging
to the board hardware. The Pinebook Pro only supports 5 V here.

Read `/scheme/power/typec` to distinguish three different quantities.

* `vbus_out` reflects the GPIO controlling the board's 5 V output.
  `vbus_present` is the controller's VBUSOK comparator. It cannot
  measure the voltage or identify who supplies it.
* `cc_advertisement` is a sample of BC_LVL while attached as a sink
  with VBUS present and no CC signalling activity. Values are
  `unknown`, `default`, `1500mA` and `3000mA`. See the
  [FUSB302B data sheet, table 37](https://www.onsemi.com/download/data-sheet/pdf/fusb302b-d.pdf#page=27).
  This sample does not establish a Power Delivery contract.
* `sink_max_ma_at_5v` and `sink_operating_uw` come from the enabled
  connector under this controller. The driver omits both fields for
  missing, ambiguous or unsupported limits. It accepts one fixed 5 V
  sink PDO, up to the board's limit of 2,500 mA, and a positive
  operating power within that envelope.

These fields do not measure actual current. A Type-C charger advertising
3 A does not increase the board's limit.

## Tests

Run from the checkout root with dtc, a host Rust toolchain and Cargo.

```sh
python3 scripts/build-board-dtb.py
PBP_BOARD_DTB="$PWD/.build/board/rk3399-pinebook-pro.dtb" scripts/test-dtb.sh
scripts/test-powerd.sh
```

The simulated controller tests exercise both CC orientations, a charger
replacing a peripheral, VBUS gating, I²C errors and suspend recovery.
The device-tree suite checks the pinned values and rejects an unrelated,
disabled or malformed connector. See [board checks](board-checks.md)
for pending physical tests, including the battery and bypass wiring.
