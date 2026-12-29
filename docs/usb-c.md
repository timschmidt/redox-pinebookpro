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

## Experimental 5 V sink

The default remains `pd_mode=off`. It allows peripherals and supplies
5 V only after the driver checks the partner and VBUS. The opt-in
`pd_mode=sink` uses only pull-downs, keeps GPIO1_A3 off, and prevents
peripheral power and the `replug` operation. This mode has been tested
in a register simulation. Its timing and electrical behavior on the
Pinebook Pro still need verification.

For an attended test after the [power and wiring checks](board-checks.md#one-attended-session),
start with the receptacle empty. As root on the new image, run

```sh
printf pd-sink > /scheme/power/typec
cat /scheme/power/typec
```

Verify `pd_mode=sink` and `vbus_out=0` before attaching the test source.
Use an inline PD analyzer to check both plug orientations and log
voltage, messages and the scheme output. The driver's only request is
for a fixed 5 V supply in position one. Its current is the lower of
the advertised value and the board limit. A non-PD source can remain
at `pd_state=waiting_for_capabilities`. The driver publishes
`pd_contract_mv=5000` and `pd_contract_ma` only after GoodCRC, Accept
and PS_RDY, while VBUS is present. These are protocol values. The
daemon never programs a charger current or changes the battery profile.

Unplug, wait for `state=nothing attached`, then run

```sh
printf pd-off > /scheme/power/typec
cat /scheme/power/typec
```

A role change while attached fails with `EBUSY`. Enabling negotiation
without valid connector limits fails with `ENODEV`. The mode expires
when the daemon restarts. If a fault stops negotiation, record
`pd_state` and disconnect. A controller fault, bad packet, hard reset or
response timeout disables the transmitter until a new attachment or
VBUS cycle. Losing VBUS or suspending drops the session. Resume keeps
the pull-downs on a surviving charger and flushes stale replies. A new
offer is required before the driver can report a contract.

The [policy](../sources/base/drivers/power/rk3399-powerd/src/pd.rs)
speaks standard SOP messages at PD 2.0, rejects role swaps and bounds
Wait retries. The [transport](../sources/base/drivers/power/rk3399-powerd/src/fusb_pd.rs)
uses the FUSB302B's automatic GoodCRC and retransmission logic, a 4 ms
service interval and an 80-byte receive FIFO. See the
[controller registers and FIFO tokens](https://www.onsemi.com/download/data-sheet/pdf/fusb302b-d.pdf#page=20).
PD source mode, alternate modes and programmable supplies remain outside
this implementation.

## Tests

Run from the checkout root with dtc, a host Rust toolchain and Cargo.

```sh
python3 scripts/build-board-dtb.py
PBP_BOARD_DTB="$PWD/.build/board/rk3399-pinebook-pro.dtb" scripts/test-dtb.sh
scripts/test-powerd.sh
```

The simulated controller tests exercise both CC orientations, a charger
replacing a peripheral, VBUS gating, I²C errors, suspend recovery,
coalesced replies, CRCs, message IDs, timeouts and resets.
The device-tree suite checks the pinned values and rejects an unrelated,
disabled or malformed connector. See [board checks](board-checks.md)
for pending physical tests, including the battery and bypass wiring.
