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
  operating power within that envelope. For sourcing,
  `source_max_ma_at_5v` requires a single fixed 5 V source PDO up
  to 1,400 mA and the correct active-high, switchable 5 V regulator.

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
Alternate modes and programmable supplies remain outside this implementation.

## Experimental 5 V source

**Bench use only.** The [one-shot source](../sources/base/drivers/power/rk3399-powerd/src/fusb_source.rs)
has passed register simulations. Neither the electrical behavior nor the
timing has been verified on the laptop. Leave the port in its default
mode for ordinary USB devices. A non-PD device will lose power if it
does not acknowledge the offer.

After resolving the [battery and supply readings](board-checks.md#battery-and-external-power),
use an attended bench with an inline analyzer and a protected, current-limited
PD test sink. Use an unmarked passive cable. Keep the receptacle empty
when selecting the role. As root on an image containing the source driver,
check for `source_max_ma_at_5v=1400`, then run

```sh
printf pd-source > /scheme/power/typec
cat /scheme/power/typec
```

Require `pd_mode=source`, `vbus_out=0` and no external VBUS before
connecting the test sink. The port uses default-current Rp. The driver
looks for one Rd, an open opposite pin and a discharged rail. It
samples CC over 120 ms and checks both pins and the rail again
before enabling the switch. It checks VBUSOK and the
[FUSB302B comparator, table 20](https://www.onsemi.com/download/data-sheet/pdf/fusb302b-d.pdf#page=21)
with nominal thresholds of 0.42 V before switch-on and 4.62 and 5.46 V
afterwards. These are coarse checks. The driver cannot enforce a current
limit, measure load current or switch the rail off if the daemon stalls.

On the analyzer, verify one fixed 5 V Source_Capabilities object, the
Request, Accept, the supply transition and PS_RDY, including each
GoodCRC. Compare the reported contract with the requested operating
current. The driver waits 35 ms after Accept is acknowledged and
reports the contract only after the PS_RDY acknowledgement. Compare
[the Linux TCPM source sequence](https://codebrowser.dev/linux/linux/drivers/usb/typec/tcpm/tcpm.c.html#4960)
and [PD timers](https://codebrowser.dev/linux/linux/include/linux/usb/pd.h.html#544).
No VCONN, role swaps, variable voltage or hard-reset recovery are
implemented. The source has one attempt with hardware retransmissions.

Test `printf pd-stop > /scheme/power/typec` while attached. Check the
rail at the analyzer and verify `vbus_out=0` and `pd_state=stopped`.
Removal, a controller fault, lost VBUS, timeout or suspend also leaves
the source disabled. Record the state before clearing it. Unplug the
sink and wait for discharge, then use `pd-off` to return to DRP. The
driver checks for an empty port before leaving this state. Repeat in the
other orientation and check ordinary removal. A daemon restart or reboot
restores the default USB policy, so remove the test load first.

## DisplayPort discovery

The [discovery code](../sources/base/drivers/power/rk3399-powerd/src/dp_vdm.rs)
runs only on request over an established 5 V source contract. Under
the same bench conditions as above, use a PD test sink emulating a
DisplayPort receiver. After `pd_state=contract`, root can run

```sh
printf dp-discover > /scheme/power/typec
cat /scheme/power/typec
```

Read the file again after a second. Check the analyzer for Discover
Identity and, for a modal partner, Discover SVIDs. Discover Modes
follows only when the partner advertises the DisplayPort SVID FF01.
A sample response from the simulated receiver is

```text
dp_state=available
partner_vid=1234
partner_pid=5678
dp_mode=2
dp_sink_pins=CD
```

The mode number is one-based. The driver decodes the plug and
receptacle fields separately, prefers assignment D (two DP lanes with
USB 3) and also reports C and E (four DP lanes). Compare the
[structured messages and timers](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/include/linux/usb/pd_vdo.h),
[assignment fields](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/include/linux/usb/typec_dp.h)
and [mode selection](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/usb/typec/altmodes/displayport.c#L103-L154).

`dp-discover` leaves lane routing untouched and stops before Enter Mode.
A missing VDM reply after GoodCRC ends discovery with `no_response`.
The source still drops power on a missing GoodCRC or a fault. Discovery
allows two 100 ms retries on Busy and at most four SVID pages. Detach,
reset and renegotiation invalidate the result. The driver rejects
discovery on the default DRP port, a sink, or a pending exchange.
This path has only been tested with a simulated FUSB302.

## Two-lane mode negotiation

Keep the analyzer and protected test sink connected. This experimental
path needs a receiver that supports assignment D. A C/E-only receiver,
a charger supplying the laptop or a cable that needs VCONN is outside
the supported set. After discovery reports `dp_state=available` and
`dp_sink_pins` contains D, root can request negotiation.

```sh
printf dp-enter > /scheme/power/typec
cat /scheme/power/typec
```

Check Enter Mode at the advertised position, Status Update (DFP_D)
and Configure (UFP_D, DisplayPort signalling, assignment D, VDO
`0x00000806`). A sink with no active connection can remain at
`dp_state=waiting_for_sink` until an Attention arrives. Only an
acknowledged configuration exposes `dp_state=configured`, `dp_pin=D`,
`dp_hpd` and `dp_irq_count`. Toggle HPD on the emulator and check
both fields. The counter tracks IRQ requests while HPD is high.
A nonzero `dp_session` identifies this configuration for its lifetime.
Check that it stays constant across Attention messages, disappears on
exit and changes on the next Configure ACK, even with the same plug.
The negotiation alone does not train a link or establish video output.

Use `printf dp-exit > /scheme/power/typec` while configured. Look for
Configure with a zero VDO, then Exit Mode and `dp_state=exited`.
A partner request to return to USB also initiates this sequence.
The driver allows 100 ms for Enter/Exit replies and 30 ms for other
VDMs after GoodCRC. If it cannot confirm an exit, or receives a soft
reset during the mode, it disarms the source. Follow the one-shot
source procedure above before reconnecting. All results to date are
from a simulated partner.

The power scheme refuses light sleep with `EBUSY` while PD is enabled.
A running source or sink needs its packet handler even with the lid
closed. It also refuses suspend to RAM from Enter Mode through Exit
Mode. Close the display client, exit the mode and disarm PD before
sleeping. Direct kernel sleep requests bypass the device checks.

## Shared PHY and AUX

`xhcid --dt` already owns both pairs on Type-C PHY 0. On the Pinebook
Pro the USB 3 pair uses lanes 0/1 in the normal orientation or 3/2
in reverse. Assignment D leaves the other two for DisplayPort.
The display driver requests **exclusive** use of the spare pair by
opening `/scheme/usb.fe800000_xhci/dp` as root with `O_RDWR`.
The xHCI directory still lists only USB ports. Directory access, stat,
and read-only opens cannot enable DP. USB-only boards, a disabled or
failed USB 3 PHY, a missing power service or an incomplete configuration
cannot grant a lease.

On open the orientation worker checks the 5 V source contract and lane
assignment, verifies the PHY polarity and A2 state, routes the transmitter
to PHY 0, calibrates AUX, requests A0 and rechecks the session. Its
[register reference](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/phy/rockchip/phy-rockchip-typec.c#L588-L719)
uses the same signed adjustments and bias settling intervals. Each mode
transition has at most 100 polls spaced 1 ms apart. USB keeps its own
lanes and clocks. In PD mode changing orientation skips the ordinary
VBUS replug.

Read at offset zero for a new snapshot. Subsequent offsets finish that
snapshot. The lines are `orientation`, `dp_pin`, `dp_session`, `dp_hpd`
and `dp_irq_count` in the same format as the power scheme. A second
open returns `EBUSY`. A new session, loss of VBUS or detach invalidates
the handle with `ENODEV` on refresh. The worker also checks every 50 ms
while the handle is open. Invalidation and last close return the pair
to A2. A late close cannot revoke the next client's handle.

The grant and register sequence have host simulation coverage only.
See [DisplayPort bring-up](displayport.md) for the transmitter firmware,
power service and device-tree checks. Leave the client stopped on a
daily-use image.

## Tests

Run from the checkout root with dtc, a host Rust toolchain and Cargo.

```sh
python3 scripts/build-board-dtb.py
PBP_BOARD_DTB="$PWD/.build/board/rk3399-pinebook-pro.dtb" scripts/test-dtb.sh
scripts/test-powerd.sh
scripts/test-displayport.sh
```

The simulated controller tests exercise both CC orientations, a charger
replacing a peripheral, VBUS gating, I²C errors, suspend recovery,
coalesced replies, CRCs, message IDs, timeouts and resets. The source
tests also exercise low residual voltage with VBUSOK clear, double Rd,
Ra, interrupted debounce, bad rails, excess requests and output shutdown
even during an I²C failure.
The device-tree suite checks the pinned values and rejects an unrelated,
disabled or malformed connector. See [board checks](board-checks.md)
for pending physical tests, including the battery and bypass wiring.
