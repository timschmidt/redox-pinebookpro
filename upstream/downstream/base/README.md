# base downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `9aa20b1a39cdbc55b7db23a798ef16e97ea1a198`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-hwd-only-start-pcid-when-the-device-tree-has-an-ecam-pci-host.patch) | hwd: only start pcid when the device tree has an ECAM PCI host | 9a83ab5b4, d60405e18 |
| [2](002-rk3399-sd-and-emmc-driver-drivers-storage-rk3399-mmcd-src-dwmmc-rs.patch) | RK3399 SD and eMMC driver / drivers/storage/rk3399-mmcd/src/dwmmc.rs | ff936a979, eeb828030, ef5d154f4, dae86c245 |
| [3](003-rk3399-sd-and-emmc-driver-drivers-storage-rk3399-mmcd-src-main-rs.patch) | RK3399 SD and eMMC driver / drivers/storage/rk3399-mmcd/src/main.rs | ff936a979, eeb828030, ef5d154f4, dae86c245 |
| [4](004-rk3399-sd-and-emmc-driver-drivers-storage-rk3399-mmcd-src-sdhci-rs.patch) | RK3399 SD and eMMC driver / drivers/storage/rk3399-mmcd/src/sdhci.rs | ff936a979, eeb828030, ef5d154f4, dae86c245 |
| [5](005-rk3399-sd-and-emmc-driver.patch) | RK3399 SD and eMMC driver | ff936a979, eeb828030, ef5d154f4, dae86c245 |
| [6](006-ohci-host-controller-drivers-usb-ohcid-src-hc-rs.patch) | OHCI host controller / drivers/usb/ohcid/src/hc.rs | 8dabffc56, 972a22e10, 659278e13, 310927106 |
| [7](007-ohci-host-controller-drivers-usb-ohcid-src-main-rs.patch) | OHCI host controller / drivers/usb/ohcid/src/main.rs | 8dabffc56, 972a22e10, 659278e13, 310927106 |
| [8](008-ohci-host-controller-drivers-usb-ohcid-src-ohci-rs.patch) | OHCI host controller / drivers/usb/ohcid/src/ohci.rs | 8dabffc56, 972a22e10, 659278e13, 310927106 |
| [9](009-ohci-host-controller-drivers-usb-ohcid-src-scheme-rs.patch) | OHCI host controller / drivers/usb/ohcid/src/scheme.rs | 8dabffc56, 972a22e10, 659278e13, 310927106 |
| [10](010-ohci-host-controller.patch) | OHCI host controller | 8dabffc56, 972a22e10, 659278e13, 310927106 |
| [11](011-ohcid-resume-rk3399-usb2-phy-host-port-before-touching-the-control.patch) | ohcid: resume RK3399 USB2 PHY host port before touching the controller | 8ee872725 |
| [12](012-init-development-overlay-service-order-ohcid-after-it.patch) | init: development overlay service; order ohcid after it | 2d80892ed |
| [13](013-rk3399-power-and-rtc-service-drivers-power-rk3399-powerd-src-i2c-r.patch) | RK3399 power and RTC service / drivers/power/rk3399-powerd/src/i2c.rs | 2ad146b78 |
| [14](014-rk3399-power-and-rtc-service-drivers-power-rk3399-powerd-src-main.patch) | RK3399 power and RTC service / drivers/power/rk3399-powerd/src/main.rs | 2ad146b78 |
| [15](015-rk3399-power-and-rtc-service-drivers-power-rk3399-powerd-src-schem.patch) | RK3399 power and RTC service / drivers/power/rk3399-powerd/src/scheme.rs | 2ad146b78 |
| [16](016-rk3399-power-and-rtc-service-drivers-power-rk3399-powerd-src-soc-r.patch) | RK3399 power and RTC service / drivers/power/rk3399-powerd/src/soc.rs | 2ad146b78 |
| [17](017-rk3399-power-and-rtc-service.patch) | RK3399 power and RTC service | 2ad146b78 |
| [18](018-rk3399-powerd-start-after-dev-overlay.patch) | rk3399-powerd: start after dev overlay | 62e26ce6a |
| [19](019-devmem-physical-register-peek-poke-tool-for-hardware-bring-up-aarc.patch) | devmem: physical register peek/poke tool for hardware bring-up (aarch64) | 2df7a2ec5 |
| [20](020-common-driver-disable-bootloader-env-switch-honor-it-in-ohcid-and.patch) | common: DRIVER_DISABLE bootloader env switch; honor it in ohcid and rk3399-powerd | 01b8f5250 |
| [21](021-devmem-initialize-common.patch) | devmem: initialize common | 5baf4ccc3 |
| [22](022-ohcid-ungate-the-rk3399-usb2-phy-reference-clock-before-using-the.patch) | ohcid: ungate the RK3399 USB2 PHY reference clock before using the controller | 0d109eac1 |
| [23](023-usbhidd-ignore-keyboard-usage-0-no-event-instead-of-warning.patch) | usbhidd: ignore keyboard usage 0 (no event) instead of warning | 529d91447 |
| [24](024-rk3399-powerd-allow-root-to-set-the-rk808-rtc-via-scheme-power-rtc.patch) | rk3399-powerd: allow root to set the RK808 RTC via /scheme/power/rtc | a5fa6a777 |
| [25](025-rk3399-powerd-keep-update-time-offset-open-across-setrens.patch) | rk3399-powerd: keep update_time_offset open across setrens | 5015bdd66 |
| [26](026-rk3399-powerd-keep-the-last-valid-battery-soc-instead-of-reporting.patch) | rk3399-powerd: keep the last valid battery SoC instead of reporting 255 as full | d509226ee |
| [27](027-rk3399-powerd-power-off-through-the-rk808-on-kernel-shutdown.patch) | rk3399-powerd: power off through the RK808 on kernel shutdown | 972183542 |
| [28](028-rk3399-powerd-cpu-temperature-and-over-temperature-power-off.patch) | rk3399-powerd: CPU temperature and over-temperature power off | 9fff8e12f |
| [29](029-rk3399-powerd-cpu-frequency-scaling-with-thermal-limits.patch) | rk3399-powerd: CPU frequency scaling with thermal limits | 0cce0cf82 |
| [30](030-rk3399-powerd-panel-backlight-brightness-via-scheme-power-backligh.patch) | rk3399-powerd: panel backlight brightness via /scheme/power/backlight | e2a09981a |
| [31](031-usb-dwc3-xhci-on-device-tree-platforms-fix-large-xhci-transfers-en.patch) | USB: DWC3 xHCI on device tree platforms; fix large xHCI transfers; enable usbscsid | 0799198b0 |
| [32](032-xhcid-bring-up-the-rk3399-type-c-phy-for-usb-3-superspeed.patch) | xhcid: bring up the RK3399 Type-C PHY for USB 3 SuperSpeed | 6fd3fb5d0 |
| [33](033-xhcid-endpoint-stall-recovery-wrapping-tds-ctl-deadlock.patch) | xhcid: endpoint stall recovery, wrapping TDs, ctl deadlock | bfa589a46 |
| [34](034-usbscsid-read-10-write-10-stall-recovery-retries.patch) | usbscsid: READ(10)/WRITE(10), stall recovery, retries | f8383690d |
| [35](035-usbscsid-1-mib-transfers-for-superspeed-devices.patch) | usbscsid: 1 MiB transfers for SuperSpeed devices | 32c8e7079 |
| [36](036-xhcid-retry-usb3-phy-power-on-on-rk3399.patch) | xhcid: retry USB3 PHY power-on on rk3399 | 86dcba313 |
| [37](037-rk3399-powerd-enable-always-on-rk808-ldos-from-the-device-tree.patch) | rk3399-powerd: enable always-on RK808 LDOs from the device tree | 6f98b3475 |
| [38](038-rk3399-audiod-drivers-audio-rk3399-audiod-src-hw-rs.patch) | rk3399-audiod / drivers/audio/rk3399-audiod/src/hw.rs | 756a565dc |
| [39](039-rk3399-audiod-drivers-audio-rk3399-audiod-src-main-rs.patch) | rk3399-audiod / drivers/audio/rk3399-audiod/src/main.rs | 756a565dc |
| [40](040-rk3399-audiod-pinebook-pro-audio-es8316-over-i2s1.patch) | rk3399-audiod: Pinebook Pro audio (ES8316 over I2S1) | 756a565dc |
| [41](041-rk3399-powerd-power-key-and-lid-switch-rk808-load-switches.patch) | rk3399-powerd: power key and lid switch; RK808 load switches | 7c7dca487 |
| [42](042-ohcid-completion-interrupts-from-the-device-tree.patch) | ohcid: completion interrupts from the device tree | 93cd745a3 |
| [43](043-rk3399-wifid-drivers-net-rk3399-wifid-src-board-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/board.rs | c4d610886 |
| [44](044-rk3399-wifid-drivers-net-rk3399-wifid-src-sdio-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/sdio.rs | c4d610886 |
| [45](045-rk3399-wifid-sdio-bring-up-of-the-pinebook-pro-bcm43456-powerd-rk8.patch) | rk3399-wifid: SDIO bring-up of the Pinebook Pro BCM43456; powerd: RK808 CLKOUT2 | c4d610886 |
| [46](046-rk3399-wifid-drivers-net-rk3399-wifid-src-bus-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/bus.rs | 6197c6f27 |
| [47](047-rk3399-wifid-drivers-net-rk3399-wifid-src-chip-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/chip.rs | 6197c6f27 |
| [48](048-rk3399-wifid-download-and-boot-the-bcm43456-firmware-sdpcm-bcdc-bu.patch) | rk3399-wifid: download and boot the BCM43456 firmware; SDPCM/BCDC bus | 6197c6f27 |
| [49](049-rk3399-wifid-drivers-net-rk3399-wifid-src-main-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/main.rs | e2b8033b2 |
| [50](050-rk3399-wifid-drivers-net-rk3399-wifid-src-wl-rs.patch) | rk3399-wifid / drivers/net/rk3399-wifid/src/wl.rs | e2b8033b2 |
| [51](051-rk3399-wifid-wpa2-station-mode-and-network-wifi-adapter.patch) | rk3399-wifid: WPA2 station mode and network.wifi adapter | e2b8033b2 |
| [52](052-netstack-answer-icmp-echo-requests-256-kib-tcp-receive-buffers.patch) | netstack: answer ICMP echo requests; 256 KiB TCP receive buffers | 62e67cf9c |
| [53](053-rk3399-mmcd-sd-card-at-50-mhz-high-speed.patch) | rk3399-mmcd: SD card at 50 MHz high speed | 71b4393c3 |
| [54](054-rk3399-mmcd-sd-block-transfers-through-the-idmac.patch) | rk3399-mmcd: SD block transfers through the IDMAC | 50f493836 |
| [55](055-ohcid-drivers-usb-ohcid-src-ehci-rs.patch) | ohcid / drivers/usb/ohcid/src/ehci.rs | 077228859 |
| [56](056-ohcid-ehci-backend-for-usb-2-0-high-speed.patch) | ohcid: EHCI backend for USB 2.0 high speed | 077228859 |
| [57](057-init-d-ohcid-also-drives-ehci.patch) | init.d: ohcid also drives EHCI | 1587dcce4 |
| [58](058-rk3399-mmcd-interrupt-driven-sd-dma-sleeping-busy-waits.patch) | rk3399-mmcd: interrupt-driven SD DMA, sleeping busy waits | 6d64e42b4 |
| [59](059-xhcid-use-the-device-tree-interrupt-for-dwc3-controllers.patch) | xhcid: use the device tree interrupt for DWC3 controllers | cb309d033 |
| [60](060-xhcid-debounce-root-port-connects-and-retry-failed-attaches.patch) | xhcid: debounce root port connects and retry failed attaches | 6590e5e76 |
| [61](061-usbhubd-enumerate-hub-ports-one-at-a-time-survive-failed-attaches.patch) | usbhubd: enumerate hub ports one at a time; survive failed attaches | 7da308466 |
| [62](062-xhcid-warm-reset-usb-3-ports-stuck-in-ss-inactive-or-compliance.patch) | xhcid: warm-reset USB 3 ports stuck in SS.Inactive or Compliance | 6d9474a0d |
| [63](063-rk3399-mmcd-emmc-read-write-with-adma2-interrupts-and-high-speed.patch) | rk3399-mmcd: eMMC read/write with ADMA2, interrupts and high speed | 697a6e2de |
| [64](064-rk3399-btd-drivers-bluetooth-rk3399-btd-src-board-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/board.rs | 5b7eaaca8 |
| [65](065-rk3399-btd-drivers-bluetooth-rk3399-btd-src-hci-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/hci.rs | 5b7eaaca8 |
| [66](066-rk3399-btd-drivers-bluetooth-rk3399-btd-src-scheme-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/scheme.rs | 5b7eaaca8 |
| [67](067-rk3399-btd-pinebook-pro-bluetooth-bcm4345c5-on-uart0.patch) | rk3399-btd: Pinebook Pro Bluetooth (BCM4345C5 on UART0) | 5b7eaaca8 |
| [68](068-rk3399-mmcd-1-mib-emmc-commands-29-34-mb-s-reads.patch) | rk3399-mmcd: 1 MiB eMMC commands (29 -> 34 MB/s reads) | 4ee9420bb |
| [69](069-rk3399-audiod-microphone-capture.patch) | rk3399-audiod: microphone capture | 18d6eb212 |
| [70](070-audiod-record-handle-drop-handles-on-close.patch) | audiod: record handle; drop handles on close | 0a8fc438f |
| [71](071-audiod-fstat-and-fpath-rk3399-audiod-deliver-capture-in-blocks.patch) | audiod: fstat and fpath; rk3399-audiod: deliver capture in blocks | a60e2156e |
| [72](072-rk3399-mmcd-sd-card-hot-plug.patch) | rk3399-mmcd: SD card hot-plug | 8ea8666d4 |
| [73](073-driver-block-stat-only-opens-partition-rescan-i-o-bounds.patch) | driver-block: stat-only opens, partition rescan, I/O bounds | c396b1525 |
| [74](074-mountd-fsd-fsd-src-exfat-disk-rs.patch) | mountd, fsd / fsd/src/exfat/disk.rs | 76e5795c7 |
| [75](075-mountd-fsd-fsd-src-exfat-mod-rs.patch) | mountd, fsd / fsd/src/exfat/mod.rs | 76e5795c7 |
| [76](076-mountd-fsd-fsd-src-exfat-tests-rs.patch) | mountd, fsd / fsd/src/exfat/tests.rs | 76e5795c7 |
| [77](077-mountd-fsd-fsd-src-exfat-volume-rs.patch) | mountd, fsd / fsd/src/exfat/volume.rs | 76e5795c7 |
| [78](078-mountd-fsd-fsd-src-fat-rs.patch) | mountd, fsd / fsd/src/fat.rs | 76e5795c7 |
| [79](079-mountd-fsd-fsd-src-scheme-rs.patch) | mountd, fsd / fsd/src/scheme.rs | 76e5795c7 |
| [80](080-mountd-fsd-mountd-src-main-rs.patch) | mountd, fsd / mountd/src/main.rs | 76e5795c7 |
| [81](081-mountd-fsd-removable-media-mounted-only-on-request.patch) | mountd, fsd: removable media, mounted only on request | 76e5795c7 |
| [82](082-initnsmgr-resolve-namespace-wildcards-live.patch) | initnsmgr: resolve namespace wildcards live | f62f1938b |
| [83](083-xhcid-acknowledge-port-changes-retry-missed-connections.patch) | xhcid: acknowledge port changes; retry missed connections | eef62e05f |
| [84](084-udsd-implement-shutdown-2-on-stream-sockets.patch) | udsd: implement shutdown(2) on stream sockets | 83dc0dffa |
| [85](085-udsd-accept-so-rcvbuf-on-stream-sockets-like-so-sndbuf.patch) | udsd: accept SO_RCVBUF on stream sockets like SO_SNDBUF | ba80a5243 |
| [86](086-procmgr-always-deliver-sigchld-to-the-parent-of-an-exiting-process.patch) | procmgr: always deliver SIGCHLD to the parent of an exiting process | 244be6755 |
| [87](087-rk3399-wifid-scheme-wifi-for-scanning-and-choosing-the-network.patch) | rk3399-wifid: /scheme/wifi for scanning and choosing the network | e4d99f930 |
| [88](088-rk3399-mmcd-fall-back-to-25-mhz-when-a-card-fails-at-50-mhz.patch) | rk3399-mmcd: fall back to 25 MHz when a card fails at 50 MHz | 8e9a62fae |
| [89](089-redox-slot-redox-slot-cargo-lock.patch) | redox-slot / redox-slot/Cargo.lock | 00ac7f170 |
| [90](090-redox-slot-redox-slot-src-main-rs.patch) | redox-slot / redox-slot/src/main.rs | 00ac7f170 |
| [91](091-redox-slot-a-b-system-slots.patch) | redox-slot: A/B system slots | 00ac7f170 |
| [92](092-redox-slot-work-in-the-initfs-and-on-real-disks.patch) | redox-slot: work in the initfs and on real disks | b33dcd33b |
| [93](093-redox-slot-status-say-when-a-slot-is-mounted-and-when-a-trial-is-c.patch) | redox-slot status: say when a slot is mounted, and when a trial is confirmed | a19cb9932 |
| [94](094-redox-slot-run-on-a-thread-with-a-64-mib-stack.patch) | redox-slot: run on a thread with a 64 MiB stack | 0c5b2a138 |
| [95](095-dhcpd-retry-until-the-link-comes-up.patch) | dhcpd: retry until the link comes up | b775dfae1 |
| [96](096-randd-seed-from-the-rk3399-trng-pool-all-entropy-sources.patch) | randd: seed from the RK3399 TRNG, pool all entropy sources | 25940fded |
| [97](097-ohcid-drivers-usb-ohcid-src-ehci-rs.patch) | ohcid / drivers/usb/ohcid/src/ehci.rs | 9605aa02b |
| [98](098-ohcid-drivers-usb-uvcd-src-main-rs.patch) | ohcid / drivers/usb/uvcd/src/main.rs | 9605aa02b |
| [99](099-ohcid-drivers-usb-uvcd-src-uvc-rs.patch) | ohcid / drivers/usb/uvcd/src/uvc.rs | 9605aa02b |
| [100](100-ohcid-ehci-isochronous-in-streams-uvcd-usb-video-class-driver.patch) | ohcid: EHCI isochronous IN streams; uvcd: USB video class driver | 9605aa02b |
| [101](101-ohcid-copy-isochronous-records-in-slices.patch) | ohcid: copy isochronous records in slices | 98cb3c20b |
| [102](102-uvcd-survive-interrupted-scheme-socket-reads.patch) | uvcd: survive interrupted scheme socket reads | 58db6af33 |
| [103](103-scheme-utils-blocking-retries-interrupted-socket-reads.patch) | scheme-utils: Blocking retries interrupted socket reads | 5a2eea612 |
| [104](104-initnsmgr-let-a-restarted-daemon-take-over-its-scheme-name.patch) | initnsmgr: let a restarted daemon take over its scheme name | 74bca4c47 |
| [105](105-initnsmgr-probe-a-scheme-s-provider-with-fstat.patch) | initnsmgr: probe a scheme's provider with fstat | 570caf41a |
| [106](106-rk3399-mmcd-hs200-with-hardware-tuning-on-the-emmc.patch) | rk3399-mmcd: HS200 with hardware tuning on the eMMC | a79608796 |
| [107](107-rk3399-btd-drivers-bluetooth-rk3399-btd-src-gatt-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/gatt.rs | b8dab3210 |
| [108](108-rk3399-btd-drivers-bluetooth-rk3399-btd-src-le-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/le.rs | b8dab3210 |
| [109](109-rk3399-btd-drivers-bluetooth-rk3399-btd-src-smp-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/smp.rs | b8dab3210 |
| [110](110-rk3399-btd-bluetooth-le-hid-host-pairing-bonding-hogp.patch) | rk3399-btd: Bluetooth LE HID host (pairing, bonding, HOGP) | b8dab3210 |
| [111](111-redox-slot-do-not-carry-the-image-being-installed-over-into-the-ne.patch) | redox-slot: do not carry the image being installed over into the new slot | 588acf79c |
| [112](112-redox-slot-keep-bluetooth-bonds-across-updates.patch) | redox-slot: keep Bluetooth bonds across updates | 53f0c77e3 |
| [113](113-inputd-don-t-log-opens-of-the-scheme-root.patch) | inputd: don't log opens of the scheme root | f93ae3e1f |
| [114](114-rk3399-powerd-ondemand-cpu-frequency-governor.patch) | rk3399-powerd: ondemand CPU frequency governor | 71c439433 |
| [115](115-rk3399-powerd-sample-cpu-load-every-20-ms-jump-to-top-speed-at-60.patch) | rk3399-powerd: sample CPU load every 20 ms, jump to top speed at 60% | d8738315a |
| [116](116-rk3399-btd-drivers-bluetooth-rk3399-btd-src-bredr-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/bredr.rs | d6014c7e4 |
| [117](117-rk3399-btd-classic-br-edr-hid-host.patch) | rk3399-btd: classic (BR/EDR) HID host | d6014c7e4 |
| [118](118-rk3399-btd-drivers-bluetooth-rk3399-btd-src-a2dp-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/a2dp.rs | 27e708c9d |
| [119](119-rk3399-btd-a2dp-source-bluetooth-headphones-and-speakers.patch) | rk3399-btd: A2DP source (Bluetooth headphones and speakers) | 27e708c9d |
| [120](120-rk3399-mmcd-re-initialize-the-emmc-after-a-system-suspend.patch) | rk3399-mmcd: re-initialize the eMMC after a system suspend | 8e3c8617d |
| [121](121-rk3399-powerd-suspend-file-and-rk808-sleep-state-preparation.patch) | rk3399-powerd: suspend file and RK808 sleep-state preparation | 2fd4febf0 |
| [122](122-rk3399-wifid-restart-the-chip-after-a-system-suspend.patch) | rk3399-wifid: restart the chip after a system suspend | f305a35cb |
| [123](123-ohcid-restart-ohci-ehci-controllers-after-a-system-suspend.patch) | ohcid: restart OHCI/EHCI controllers after a system suspend | ff8ddecd3 |
| [124](124-rk3399-audiod-restart-codec-i2s-and-dma-after-a-system-suspend.patch) | rk3399-audiod: restart codec, I2S and DMA after a system suspend | 8c70b2ce3 |
| [125](125-rk3399-powerd-restore-the-panel-and-arm-the-power-key-around-suspe.patch) | rk3399-powerd: restore the panel and arm the power key around suspend | 90b831dcc |
| [126](126-rk3399-powerd-power-key-wake-modes-level-low-without-debounce-by-d.patch) | rk3399-powerd: power key wake modes; level low without debounce by default | 48b4e33c8 |
| [127](127-rk3399-powerd-suspend-with-a-single-write.patch) | rk3399-powerd: suspend with a single write | d16607024 |
| [128](128-rk3399-powerd-hold-the-gpio0-interrupt-so-the-power-key-can-wake-v.patch) | rk3399-powerd: hold the GPIO0 interrupt so the power key can wake via the GIC | 4262dcde6 |
| [129](129-rk3399-powerd-open-the-gpio0-interrupt-with-o-creat.patch) | rk3399-powerd: open the GPIO0 interrupt with O_CREAT | e9b62cc17 |
| [130](130-rk3399-btd-restart-the-controller-after-a-system-suspend-powerd-ra.patch) | rk3399-btd: restart the controller after a system suspend; powerd rails-off test mode | 9ac2fbf08 |
| [131](131-usbhidd-volume-media-and-brightness-keys.patch) | usbhidd: volume, media and brightness keys | 60fce5561 |
| [132](132-pcid-rk3399-pcie-root-complex-nvmed-fixes-for-intx-and-small-queue.patch) | pcid: RK3399 PCIe root complex; nvmed: fixes for INTx and small queues | 9b10b1cfc |
| [133](133-rk3399-pcie-probe-late-from-the-rootfs-skip-a-device-that-stalled.patch) | RK3399 PCIe: probe late from the rootfs, skip a device that stalled | e5e684edc |
| [134](134-driver-block-honour-byte-offsets-in-the-ring-disk-scheme-nvmed.patch) | driver-block: honour byte offsets in the ring disk scheme (nvmed) | b28036bd8 |
| [135](135-pcid-hold-perst-500-ms-on-the-rk3399-nvmed-mark-a-panicked-probe.patch) | pcid: hold PERST# 500 ms on the RK3399; nvmed: mark a panicked probe | 6000b5941 |
| [136](136-rk3399-powerd-usb-c-port-fusb302-attach-detection-vbus-switch.patch) | rk3399-powerd: USB-C port (FUSB302 attach detection, VBUS switch) | 00edacef4 |
| [137](137-xhcid-superspeed-on-the-pinebook-pro-usb-c-port.patch) | xhcid: SuperSpeed on the Pinebook Pro USB-C port | a38689ba7 |
| [138](138-xhcid-serve-the-scheme-from-several-threads.patch) | xhcid: serve the scheme from several threads | 9514109a9 |
| [139](139-usbnetd-usb-ethernet-cdc-ecm.patch) | usbnetd: USB Ethernet (CDC ECM) | 1d56eb6e5 |
| [140](140-redox-slot-carry-var-lib-pcid-into-the-new-slot.patch) | redox-slot: carry /var/lib/pcid into the new slot | 6c9d08b32 |
| [141](141-rk3399-powerd-write-replug-to-scheme-power-typec.patch) | rk3399-powerd: write 'replug' to /scheme/power/typec | 03a0c554d |
| [142](142-xhcid-re-enumerate-a-replugged-device-no-locks-held-across-command.patch) | xhcid: re-enumerate a replugged device; no locks held across commands | f4ed4583a |
| [143](143-xhcid-superspeed-for-usb-c-devices-plugged-in-after-boot.patch) | xhcid: SuperSpeed for USB-C devices plugged in after boot | 1510bdbf5 |
| [144](144-rk3399-btd-avrcp-target-media-keys-and-a-discoverable-window.patch) | rk3399-btd: AVRCP target (media keys) and a discoverable window | f1e1dd1d2 |
| [145](145-rk3399-spinord-spi-nor-flash-driver.patch) | rk3399-spinord: SPI NOR flash driver | edd8cf3b1 |
| [146](146-caps-lock-inputd-applies-it-to-letters-usbhidd-lights-the-led.patch) | Caps Lock: inputd applies it to letters, usbhidd lights the LED | 36affeffb |
| [147](147-rk3399-btd-drivers-bluetooth-rk3399-btd-src-hfp-rs.patch) | rk3399-btd / drivers/bluetooth/rk3399-btd/src/hfp.rs | d3c8155f0 |
| [148](148-rk3399-btd-hands-free-profile-audio-gateway-rfcomm-at-sco-voice.patch) | rk3399-btd: hands-free profile audio gateway (RFCOMM, AT, SCO voice) | d3c8155f0 |
| [149](149-usbnetd-cdc-ncm.patch) | usbnetd: CDC NCM | d7bed0245 |
| [150](150-netstack-give-smoltcp-a-running-clock.patch) | netstack: give smoltcp a running clock | 24148983e |
| [151](151-rk3399-btd-give-the-radio-back-to-wi-fi-when-bluetooth-is-idle.patch) | rk3399-btd: give the radio back to Wi-Fi when Bluetooth is idle | 6edb3c4ad |
| [152](152-rk3399-gpud-mali-t860-bring-up-first-gpu-jobs.patch) | rk3399-gpud: Mali-T860 bring-up, first GPU jobs | ea880d07a |
| [153](153-rk3399-gpud-first-gpu-rendering-a-fragment-job-clears-a-render-tar.patch) | rk3399-gpud: first GPU rendering, a fragment job clears a render target | 7188809b4 |
| [154](154-rk3399-gpud-keep-the-gpu-powered-down-while-unused.patch) | rk3399-gpud: keep the GPU powered down while unused | 4848150ec |
| [155](155-rk3399-gpud-drivers-graphics-rk3399-gpud-src-drm-rs.patch) | rk3399-gpud / drivers/graphics/rk3399-gpud/src/drm.rs | 3112738c2 |
| [156](156-rk3399-gpud-panfrost-compatible-drm-render-node.patch) | rk3399-gpud: Panfrost-compatible DRM render node | 3112738c2 |
| [157](157-cargo-lock-rk3399-gpud-scheme-dependencies.patch) | Cargo.lock: rk3399-gpud scheme dependencies | 3403d9b62 |
| [158](158-rk3399-gpud-t860-quirk-registers-gltri-gles-test.patch) | rk3399-gpud: T860 quirk registers; gltri GLES test | ec556cca3 |
| [159](159-rk3399-gpud-spin-before-sleeping-when-polling-the-gpu.patch) | rk3399-gpud: spin before sleeping when polling the GPU | 7359635d4 |
| [160](160-rk3399-gpud-glwin-test-gles2-in-an-orbital-window-via-egl.patch) | rk3399-gpud: glwin test (GLES2 in an Orbital window via EGL) | c70ddbbc3 |
| [161](161-rk3399-gpud-sdlgl-test-legacy-gl-through-sdl2-s-orbital-backend.patch) | rk3399-gpud: sdlgl test (legacy GL through SDL2's Orbital backend) | f56bd7d31 |
| [162](162-rk3399-gpud-read-thread-tls-alloc-and-afbc-features-from-the-gpu.patch) | rk3399-gpud: read THREAD_TLS_ALLOC and AFBC_FEATURES from the GPU | fd5c9fae6 |
| [163](163-rk3399-gpud-don-t-misreport-a-gpu-domain-power-up-as-failed.patch) | rk3399-gpud: don't misreport a GPU domain power-up as failed | 0ed1874d8 |
| [164](164-redox-slot-do-not-panic-when-stdout-is-closed.patch) | redox-slot: do not panic when stdout is closed | 7317bdd3c |
| [165](165-netstack-don-t-hand-out-a-tcp-connection-before-its-handshake-comp.patch) | netstack: don't hand out a TCP connection before its handshake completes | c5cf5cfce |
| [166](166-netstack-close-accepted-tcp-connections-properly-and-stop-leaking.patch) | netstack: close accepted TCP connections properly, and stop leaking them | b5d3cf67c |
| [167](167-netstack-a-connected-dup-waits-for-a-tcp-handshake.patch) | netstack: a 'connected' dup waits for a TCP handshake | 97f0f28fc |
| [168](168-xhcid-interrupts-under-load-reactor-never-sleeps-through-a-request.patch) | xhcid: interrupts under load; reactor never sleeps through a request | 53d072d5d |
| [169](169-usbnetd-prefer-ecm-over-ncm-traffic-counters.patch) | usbnetd: prefer ECM over NCM; traffic counters | 12c22cee7 |
| [170](170-netstack-several-network-adapters-added-and-removed-while-running.patch) | netstack: several network adapters, added and removed while running | 011214555 |
| [171](171-dhcpd-watch-every-interface-resend-discover-claim-the-interface.patch) | dhcpd: watch every interface; resend Discover; claim the interface | 563740c45 |
| [172](172-netstack-drop-an-adapter-whose-driver-went-away.patch) | netstack: drop an adapter whose driver went away | 949ddeb3e |
| [173](173-netstack-refresh-arp-entries-in-use-before-they-expire.patch) | netstack: refresh ARP entries in use before they expire | f13ee3be8 |
| [174](174-rk3399-audiod-poll-once-a-second-when-idle.patch) | rk3399-audiod: poll once a second when idle | ab8e87dce |
| [175](175-audiod-stop-feeding-the-driver-while-nothing-plays.patch) | audiod: stop feeding the driver while nothing plays | 7ce7fcba2 |
| [176](176-audiod-keep-mixing-while-a-record-handle-is-open.patch) | audiod: keep mixing while a record handle is open | 110e4a801 |
| [177](177-procmgr-end-the-process-when-a-thread-dies-of-a-cpu-exception.patch) | procmgr: end the process when a thread dies of a CPU exception | 9426c265e |
| [178](178-ptyd-report-the-pty-number-while-the-pty-is-still-locked.patch) | ptyd: report the pty number while the pty is still locked | 0ec320ed0 |
| [179](179-udsd-give-the-second-socket-of-a-dgram-socketpair-a-send-buffer.patch) | udsd: give the second socket of a dgram socketpair a send buffer | b07d39731 |
| [180](180-nvmed-honor-mdts-and-use-prp-lists-instead-of-8-kib-commands.patch) | nvmed: honor MDTS and use PRP lists instead of 8 KiB commands | ac1dd157a |
| [181](181-rk3399-wifid-read-frames-the-card-never-announced.patch) | rk3399-wifid: read frames the card never announced | 74cacb060 |
| [182](182-zerod-dev-null-and-dev-zero-poll-as-ready-null-s-fpath-says-null.patch) | zerod: /dev/null and /dev/zero poll as ready; null's fpath says null | a42582086 |
| [183](183-makefile-dev-fd-scheme-libc-fd.patch) | Makefile: /dev/fd -> /scheme/libc/fd | 5021632fd |
| [184](184-mountd-mount-umount-and-lsblk-commands.patch) | mountd: mount, umount and lsblk commands | f3fd3c303 |
| [185](185-xhcid-ohcid-list-directories-with-getdents.patch) | xhcid, ohcid: list directories with getdents | 91b364fc9 |
| [186](186-lsusb-list-usb-devices.patch) | lsusb: list USB devices | 3f08f9d97 |
| [187](187-pcid-read-only-config-file-per-device-lspci.patch) | pcid: read-only config file per device; lspci | 2260a2760 |
| [188](188-netstack-netcfg-directories-answer-getdents-enoent-for-missing-nod.patch) | netstack: netcfg directories answer getdents; ENOENT for missing nodes | e3ec8839c |
| [189](189-ip-iproute2-style-network-configuration-command.patch) | ip: iproute2-style network configuration command | 4fe0d4a57 |
| [190](190-logd-scheme-log-backlog-drop-sinks-whose-reader-is-gone.patch) | logd: /scheme/log/backlog; drop sinks whose reader is gone | 832177c34 |
| [191](191-netstack-netcfg-sockets-list-netstat-and-ss.patch) | netstack: netcfg sockets list; netstat and ss | cbebd3670 |
| [192](192-netstack-released-ports-come-back-icmp-errors-for-a-udp-port.patch) | netstack: released ports come back; ICMP errors for a UDP port | f1a15429a |
| [193](193-netstack-settings-of-unbound-sockets-eagain-on-socket-timeouts.patch) | netstack: settings of unbound sockets; EAGAIN on socket timeouts | 082381bc5 |
| [194](194-init-clear-the-login-records-var-run-utmp-at-boot.patch) | init: clear the login records (/var/run/utmp) at boot | 527b0184d |
| [195](195-procmgr-root-only-fds-pid-and-fds-pid-n.patch) | procmgr: root-only fds/PID and fds/PID/N | df9b34e56 |
| [196](196-init-reap-all-children-waitpid-1-not-only-its-process-group.patch) | init: reap all children (waitpid -1), not only its process group | f50b4318c |
| [197](197-procmgr-give-init-the-exiting-process-s-pending-child-statuses.patch) | procmgr: give init the exiting process's pending child statuses | 5281f6453 |
| [198](198-procmgr-accept-fcntl-and-fsync-on-the-ps-and-fds-text-files.patch) | procmgr: accept fcntl and fsync on the ps and fds text files | 0782d5ff6 |
| [199](199-procmgr-answer-fstat-and-fsync-std-fs-calls-on-the-ps-and-fds-file.patch) | procmgr: answer fstat and fsync (std fs calls) on the ps and fds files | 48ab61371 |
| [200](200-ptyd-send-sigwinch-to-the-foreground-group-when-the-window-size-ch.patch) | ptyd: send SIGWINCH to the foreground group when the window size changes | a42850ec8 |
| [201](201-ptyd-signal-the-tcsetpgrp-foreground-group-first.patch) | ptyd: signal the tcsetpgrp foreground group first | 6b3ffa713 |
| [202](202-redox-slot-keep-the-ssh-host-keys-and-the-sshd-switch-across-insta.patch) | redox-slot: keep the SSH host keys and the sshd switch across installs | 881a33ecb |
| [203](203-redox-slot-keep-the-ml-dsa-ssh-host-key-too.patch) | redox-slot: keep the ML-DSA SSH host key too | ec8857513 |
| [204](204-ptyd-terminals-have-a-mode-and-owner-fchmod-fchown.patch) | ptyd: terminals have a mode and owner (fchmod, fchown) | 95af3df21 |
| [205](205-netstack-a-tcp-handle-keeps-its-port-release-it-from-there.patch) | netstack: a TCP handle keeps its port; release it from there | 5f560222d |
| [206](206-netstack-listen-again-on-a-port-that-only-old-connections-hold.patch) | netstack: listen again on a port that only old connections hold | 3edb169a7 |
| [207](207-procmgr-scheme-proc-trace-pid-a-trace-handle-of-the-main-thread.patch) | procmgr: /scheme/proc/trace/PID, a trace handle of the main thread | dc0a2fcf3 |
| [208](208-procmgr-trace-pid-regs-int-regs-float-and-debug-regs-for-debuggers.patch) | procmgr: trace/PID/regs/int, regs/float and debug-regs for debuggers | c18608a45 |
| [209](209-redox-slot-mark-good-tell-the-kernel-the-trial-boot-made-it.patch) | redox-slot mark-good: tell the kernel the trial boot made it | b0b70fa3a |
| [210](210-redox-slot-put-copy-a-file-into-the-slot-that-is-not-running.patch) | redox-slot put: copy a file into the slot that is not running | d964191bc |
| [211](211-redox-slot-boot-ls-boot-get-and-boot-put-for-the-boot-partition.patch) | redox-slot: boot-ls, boot-get and boot-put for the boot partition | 58687d77a |
| [212](212-initfs-strip-the-binaries.patch) | initfs: strip the binaries | ff87238d6 |
| [213](213-rk3399-audiod-record-and-play-through-a-bluetooth-hands-free-heads.patch) | rk3399-audiod: record and play through a Bluetooth hands-free headset | d4731811a |
| [214](214-rk3399-audiod-poll-timer-for-one-deadline-per-timer-handle.patch) | rk3399-audiod: poll timer for one deadline per timer handle | 27cec1674 |
| [215](215-ipcd-example-arm-the-timer-s-next-deadline-after-each-event.patch) | ipcd example: arm the timer's next deadline after each event | d6d487fd0 |
| [216](216-procmgr-fence-between-a-process-signal-s-pending-bit-and-the-threa.patch) | procmgr: fence between a process signal's pending bit and the thread masks | 5723e58b5 |
| [217](217-init-d-keep-the-last-four-boots-kernel-logs-in-var-log-kernel.patch) | init.d: keep the last four boots' kernel logs in /var/log/kernel | 6362c72a3 |
| [218](218-ptyd-make-packet-mode-tiocpkt-switchable-for-plain-data-masters.patch) | ptyd: make packet mode (TIOCPKT) switchable, for plain-data masters | 560e4c618 |
| [219](219-ptyd-fix-the-build-of-the-master-read-s-plain-data-branch.patch) | ptyd: fix the build of the master read's plain-data branch | 9cbdc0969 |
| [220](220-netstack-fstat-on-sockets-reports-s-ifsock.patch) | netstack: fstat on sockets reports S_IFSOCK | 7213d86bd |
| [221](221-procmgr-kill-1-leaves-out-init-and-the-caller.patch) | procmgr: kill(-1) leaves out init and the caller | 5adf40b9f |
| [222](222-udsd-bound-stream-socket-buffers-256-kib.patch) | udsd: bound stream socket buffers (256 KiB) | a63d5a3c7 |
| [223](223-udsd-bound-datagram-socket-queues-256-kib.patch) | udsd: bound datagram socket queues (256 KiB) | 137db10a6 |
| [224](224-udsd-accept-so-reuseaddr-so-reuseport-so-keepalive-so-sndbuf-floor.patch) | udsd: accept SO_REUSEADDR/SO_REUSEPORT/SO_KEEPALIVE; SO_SNDBUF floor | ad84efae5 |
| [225](225-ptyd-master-reports-hang-up-eio-readable-when-the-slaves-close.patch) | ptyd: master reports hang-up (EIO, readable) when the slaves close | c1483af47 |
| [226](226-netstack-a-listening-tcp-socket-is-readable-only-with-a-connection.patch) | netstack: a listening TCP socket is readable only with a connection | f6270fd3d |
| [227](227-netstack-tcp-listen-backlog.patch) | netstack: TCP listen backlog | db7587226 |
| [228](228-netstack-keep-so-reuseaddr-and-other-on-off-socket-options.patch) | netstack: keep SO_REUSEADDR and other on/off socket options | c467cff2c |
| [229](229-netstack-enotconn-for-i-o-and-getpeername-on-an-unconnected-socket.patch) | netstack: ENOTCONN for I/O and getpeername on an unconnected socket | a7a744f5c |
| [230](230-netstack-bind-an-unbound-udp-socket-on-its-first-send-or-connect.patch) | netstack: bind an unbound UDP socket on its first send or connect | c8b37e830 |
| [231](231-netstack-an-event-reports-all-the-readiness-of-the-socket.patch) | netstack: an event reports all the readiness of the socket | e51e8c151 |
| [232](232-netstack-refill-tcp-listeners-between-the-packets-of-a-poll.patch) | netstack: refill TCP listeners between the packets of a poll | 14232ca92 |
| [233](233-netstack-a-write-that-leaves-room-is-no-new-event-write-edge.patch) | netstack: a write that leaves room is no new EVENT_WRITE edge | 175c0ea0d |
| [234](234-udsd-send-a-datagram-to-an-address-two-fd-sendmsg.patch) | udsd: send a datagram to an address (two-fd SendMsg) | f5a83c949 |
| [235](235-netstack-connect-on-a-bound-tcp-socket-connects-from-its-port.patch) | netstack: connect() on a bound TCP socket connects from its port | c427499c6 |
| [236](236-netstack-tcp-recvmsg-returns-an-empty-message-at-end-of-stream.patch) | netstack: TCP recvmsg returns an empty message at end of stream | 66812d8ea |
| [237](237-netstack-no-panics-on-short-udp-buffers-or-failed-sends-msg-peek.patch) | netstack: no panics on short UDP buffers or failed sends; MSG_PEEK | 64a299a20 |
| [238](238-udsd-a-stream-connect-completes-once-queued-at-the-listener.patch) | udsd: a stream connect completes once queued at the listener | 47f211589 |
| [239](239-netstack-reset-a-tcp-connection-closed-with-unread-data.patch) | netstack: reset a TCP connection closed with unread data | 87d15944f |
| [240](240-netstack-udp-recvmsg-reports-the-datagram-s-length-msg-trunc.patch) | netstack: UDP recvmsg reports the datagram's length (MSG_TRUNC) | 43265a012 |
| [241](241-udsd-getpeername-reports-a-peer-that-has-closed.patch) | udsd: getpeername reports a peer that has closed | a9da5d8f4 |
| [242](242-udsd-keep-a-stream-connection-whose-client-closed-before-accept.patch) | udsd: keep a stream connection whose client closed before accept | e5e18a1f0 |
| [243](243-udsd-msg-peek-on-stream-sockets-repeat-connect-gives-eisconn.patch) | udsd: MSG_PEEK on stream sockets; repeat connect gives EISCONN | 222242dd6 |
| [244](244-udsd-sendmsg-and-fd-passing-before-accept-park-with-the-client.patch) | udsd: sendmsg and fd passing before accept() park with the client | 462fd26af |
| [245](245-udsd-a-stream-send-takes-only-what-fits-under-the-send-limit.patch) | udsd: a stream send takes only what fits under the send limit | 935273572 |
| [246](246-procmgr-keep-pending-signals-across-exec.patch) | procmgr: keep pending signals across exec | f9d0dcf6f |
| [247](247-netstack-tcp-nodelay.patch) | netstack: TCP_NODELAY | 24bc27eb3 |
| [248](248-netstack-report-tcp-resets-like-other-systems.patch) | netstack: report TCP resets like other systems | c063a4f43 |
| [249](249-procmgr-a-forked-child-starts-with-no-pending-signals.patch) | procmgr: a forked child starts with no pending signals | 3df1c77a7 |
| [250](250-netstack-socket-level-options-work-again.patch) | netstack: socket-level options work again | 141af683b |
| [251](251-udsd-do-not-notify-the-listener-of-data-sent-before-accept.patch) | udsd: do not notify the listener of data sent before accept | f46bb4361 |
| [252](252-netstack-an-unbound-socket-can-be-watched-and-is-writable.patch) | netstack: an unbound socket can be watched and is writable | 6d7ffccf0 |
| [253](253-netstack-fragment-and-reassemble-ipv4-datagrams.patch) | netstack: fragment and reassemble IPv4 datagrams | dd1511d21 |
| [254](254-netstack-receive-full-size-ethernet-frames-mtu-1500.patch) | netstack: receive full-size Ethernet frames; MTU 1500 | 49ee89b79 |
| [255](255-netstack-keep-up-to-64-connections-waiting-for-accept.patch) | netstack: keep up to 64 connections waiting for accept() | 285334475 |
| [256](256-netstack-wake-up-for-every-socket-deadline-not-only-after-a-time-e.patch) | netstack: wake up for every socket deadline, not only after a time event | 3dadb3aa1 |
| [257](257-netstack-track-the-one-armed-time-event-not-a-set-of-them.patch) | netstack: track the one armed time event, not a set of them | 3f4316b9d |
| [258](258-procmgr-trace-pid-n-names-thread-n-of-a-process.patch) | procmgr: trace/PID.N names thread N of a process | ee9271c18 |
| [259](259-ipcd-an-unlinked-shm-object-no-longer-answers-to-its-name.patch) | ipcd: an unlinked shm object no longer answers to its name | 019f4ddf2 |
| [260](260-udsd-unbind-a-stream-socket-that-bind-already-set-listening.patch) | udsd: unbind a stream socket that bind already set listening | 9082e8c2a |
| [261](261-udsd-refuse-connections-to-a-closed-unix-socket.patch) | udsd: refuse connections to a closed Unix socket | 2f709013f |
| [262](262-netstack-a-tcp-connect-fails-with-etimedout-after-127-s-without-an.patch) | netstack: a TCP connect fails with ETIMEDOUT after 127 s without answer | b0dc8db1b |
| [263](263-netstack-a-bound-tcp-socket-takes-connections-only-after-listen.patch) | netstack: a bound TCP socket takes connections only after listen() | f7ec1d6b5 |
| [264](264-netstack-tcp-getpeername-is-enotconn-without-a-peer.patch) | netstack: TCP getpeername is ENOTCONN without a peer | df9a215d1 |
| [265](265-netstack-connected-udp-sockets-take-the-route-s-source-address.patch) | netstack: connected UDP sockets take the route's source address | d61336268 |
| [266](266-procmgr-waitpid-skips-stop-continue-statuses-it-was-not-asked-for.patch) | procmgr: waitpid() skips stop/continue statuses it was not asked for | 67bec31ff |
| [267](267-procmgr-waitid-s-wnowait-and-waiting-without-terminated-children.patch) | procmgr: waitid's WNOWAIT, and waiting without terminated children | da9f3cb91 |
| [268](268-netstack-recvmsg-after-shutdown-shut-rd-is-end-of-file.patch) | netstack: recvmsg after shutdown(SHUT_RD) is end of file | a930e6201 |
| [269](269-udsd-posix-errors-and-readiness-for-unix-stream-sockets.patch) | udsd: POSIX errors and readiness for Unix stream sockets | bc8ece541 |
| [270](270-ptyd-procmgr-controlling-terminals-belong-to-sessions.patch) | ptyd, procmgr: controlling terminals belong to sessions | d7704fc0d |
| [271](271-getty-make-the-terminal-the-login-session-s-controlling-terminal.patch) | getty: make the terminal the login session's controlling terminal | 60478d4f1 |
| [272](272-netstack-bind-twice-is-einval-bind-to-another-host-s-address-is-ea.patch) | netstack: bind twice is EINVAL; bind to another host's address is EADDRNOTAVAIL | 1a84bcc8f |
| [273](273-netstack-errors-of-a-udp-socket-without-a-peer-as-on-linux.patch) | netstack: errors of a UDP socket without a peer, as on Linux | 0f75027a8 |
| [274](274--dev-console-the-kernel-s-debug-console.patch) | /dev/console: the kernel's debug console | c787aa0f4 |
| [275](275-udsd-a-hung-up-stream-socket-is-not-writable.patch) | udsd: a hung-up stream socket is not writable | cf347e588 |
| [276](276-procmgr-priorities-of-process-groups-and-users.patch) | procmgr: priorities of process groups and users | 12c04c265 |
| [277](277-netstack-a-subnet-s-broadcast-address-is-bindable.patch) | netstack: a subnet's broadcast address is bindable | 0b9135946 |
| [278](278-ipcd-system-v-shared-memory-scheme-sysvshm.patch) | ipcd: System V shared memory scheme (sysvshm) | b2df0d1fa |
| [279](279-ipcd-ipcd-src-sysvmsg-rs.patch) | ipcd / ipcd/src/sysvmsg.rs | 4d0e09206, d60c44940 |
| [280](280-ipcd-ipcd-src-sysvsem-rs.patch) | ipcd / ipcd/src/sysvsem.rs | 4d0e09206, d60c44940 |
| [281](281-ipcd-system-v-message-queues-sysvmsg-and-semaphores-sysvsem.patch) | ipcd: System V message queues (sysvmsg) and semaphores (sysvsem) | 4d0e09206, d60c44940 |
| [282](282-ipcd-posix-message-queues-mqueue.patch) | ipcd: POSIX message queues (mqueue) | 20e096e7d |
| [283](283-ipcd-mqueue-the-attr-handle-reads-from-the-start.patch) | ipcd mqueue: the attr handle reads from the start | 34be99d66 |
| [284](284-procmgr-queue-the-information-of-standard-signals-sent-by-sigqueue.patch) | procmgr: queue the information of standard signals sent by sigqueue | 904fcfcec |
| [285](285-netstack-econnrefused-after-a-udp-datagram-to-a-closed-local-port.patch) | netstack: ECONNREFUSED after a UDP datagram to a closed local port | 20149a6a5 |
| [286](286-netstack-pollerr-while-a-socket-error-is-pending-pollin-after-shut.patch) | netstack: POLLERR while a socket error is pending, POLLIN after SHUT_RD | f7c4ce673 |
| [287](287-netstack-name-event-err-itself-and-keep-it-in-fevent-s-answer.patch) | netstack: name EVENT_ERR itself and keep it in fevent's answer | c38b6d0c1 |
| [288](288-netstack-deliver-packets-to-the-host-s-own-addresses-through-loopb.patch) | netstack: deliver packets to the host's own addresses through loopback | 6014a2a50 |
| [289](289-netstack-udp-peer-0-0-0-0-peers-on-port-0-and-reconnecting.patch) | netstack: UDP peer 0.0.0.0, peers on port 0, and reconnecting | 7673e5f72 |
| [290](290-netstack-udp-sockets-that-all-set-so-reuseaddr-share-a-port.patch) | netstack: UDP sockets that all set SO_REUSEADDR share a port | 15231eb0d |
| [291](291-netstack-getpeername-of-a-udp-socket-whose-peer-port-is-0-is-enotc.patch) | netstack: getpeername() of a UDP socket whose peer port is 0 is ENOTCONN | ddb3a4272 |
| [292](292-netstack-a-udp-socket-connected-to-a-broadcast-address-gets-a-sour.patch) | netstack: a UDP socket connected to a broadcast address gets a source address | 154071a32 |
| [293](293-rk3399-mmcd-pick-the-sd-sample-phase-that-works-at-50-mhz.patch) | rk3399-mmcd: pick the SD sample phase that works at 50 MHz | 4159a4e36 |
| [294](294-rk3399-powerd-setting-the-rtc-keeps-a-system-clock-already-in-that.patch) | rk3399-powerd: setting the RTC keeps a system clock already in that second | 783aa6b50 |
| [295](295-udsd-recvmsg-on-a-client-that-is-not-accepted-yet-waits-as-read-do.patch) | udsd: recvmsg on a client that is not accepted yet waits, as read does | 2c43175d3 |
| [296](296-procmgr-rlimit-nofile-starts-at-1024-hard-limit-65536.patch) | procmgr: RLIMIT_NOFILE starts at 1024, hard limit 65536 | 0b3d4634a |
| [297](297-procmgr-sigkill-a-child-that-was-never-started.patch) | procmgr: SIGKILL a child that was never started | 4c297598a, 2d0356c47 |
| [298](298-rk3399-i2c-progress.patch) | RK3399 I²C polling deadlines (Codex) | 7edff0660 |
| [299](299-standalone-target-flags.patch) | Keep Redoxer target flags for redox-slot (Codex) | 4c5029640 |
| [300](300-optional-init-tools.patch) | Handle missing overlay and sync (Codex) | 008303fb4 |
| [301](301-init-scheme-condition.patch) | Require a registered device before starting audiod (Codex) | eb1bc15eb |
| [302](302-pmu-power-key-wake.patch) | Arm PMU wake on a low-going Pinebook Pro power key (Codex) | ae279e9a4 |
| [303](303-typec-resume.patch) | Revalidate USB-C after returning from suspend (Codex) | dccb4f46f |
| [304](304-acpi-pci-route.patch) | Expose ACPI PCI root bus interrupt routing (Codex) | f6bb2ac15 |
| [305](305-acpi-arm-pci-intx.patch) | Use ACPI interrupt routes for AArch64 PCI clients (Codex) | a3eda4eb8 |
| [306](306-virtio-pci-intx.patch) | Use PCI INTx for virtio devices without MSI-X (Codex) | e281e4448 |
| [307](307-pcid-share-intx.patch) | Allow PCI functions on the same level-triggered line (Codex) | 1c063d206 |
| [308](308-pmu-wake-timeout.patch) | Offer an additional timer wake source for RK3399 suspend (Codex) | 2252aa5d3 |
| [309](309-battery-design-limit.patch) | Qualify charge readings against the monitored battery (Codex) | 8cc10a21e |
| [310](310-typec-sink-policy.patch) | Validate the connector and report USB-C current limits (Codex) | 86617b425 |
| [311](311-rk3399-fusb302-pd-sink.patch) | Add an opt-in 5 V USB PD sink with a simulated FUSB302B (Codex) | 7a4b0f982 |
| [312](312-slot-boot-disk.patch) | Match the A/B boot disk when two media are present (Codex) | d570a6c04 |
| [313](313-slot-migration-bounds.patch) | Validate A/B migration layout before overwriting a partition (Codex) | 66bed299f |
| [314](314-slot-verify-clone.patch) | Verify the inactive RedoxFS before scheduling it (Codex) | 5d6c68be3 |
| [315](315-slot-keep-failures.patch) | Preserve user directory modes and stop on copy errors (Codex) | 6669569cf |
| [316](316-powerd-partial-resume.patch) | Restore display and time after an incomplete CPU restart (Codex) | 1d904ffed |
| [317](317-powerd-light-sleep.patch) | Use the power key bank for short, timed light sleep (Codex) | d2cd8a296 |
| [318](318-nvme-probe-failure.patch) | Isolate NVMe namespace probe failures (Codex) | 2d3de4f45 |
| [319](319-nvme-ready.patch) | Check NVMe status and mapped doorbells (Codex) | ffa474af2 |
| [320](320-nvme-geometry.patch) | Validate NVMe discovery and transfer sizes (Codex) | fd82acf2d |
| [321](321-nvme-phase-ordering.patch) | Order NVMe completion loads after the phase tag (Codex) | a909a80da |
| [322](322-pci-types.patch) | Use the checked pci_types configuration parser (Codex) | 162a47205 |
| [323](323-pci-enumeration.patch) | Tolerate missing PCI configuration responses (Codex) | 527496ec8 |
| [324](324-pcie-guard.patch) | Guard the full RK3399 configuration scan (Codex) | 814124675 |
| [325](325-pcie-board.patch) | Check RK3399 PCIe device-tree resources (Codex) | 97fac7454 |
| [326](326-cw2015-soc.patch) | Separate raw state of charge from trusted capacity (Codex) | a2be9ff89 |
| [327](327-slot-readback.patch) | Compare regular files on an unmounted slot (Codex) | dbcbeb914 |
| [328](328-slot-options.patch) | Reject unrecognised migration and install options (Codex) | b7c7c5a4c |
| [329](329-cpufreq-selector-retry.patch) | Recover one transient RK3399 selector read timeout (Codex) | 3377e954b |
| [330](330-stage-slot.patch) | Stage an A/B root without writing the boot partition (Codex) | 4be323398 |
| [331](331-sd-phase.patch) | Validate the chosen SD sample phase (Codex) | 72f89b77b |
| [332](332-ring-access.patch) | Keep exclusive disk access while a ring owns the file (Codex) | 969310499 |
| [333](333-ring-eof.patch) | Use the common block driver for ordinary NVMe partition I/O (Codex) | a45cca9d4 |
| [334](334-fixed-pd-source.patch) | Bound fixed USB PD source requests to the board supply (Codex) | 42981c550 |
| [335](335-pd-source-switch.patch) | Gate one-shot source negotiation and cut VBUS before I²C cleanup (Codex) | 910ccb562 |
| [336](336-xhci-publish.patch) | Publish xHCI commands and transfers after registration (Codex) | 662fc853d |
| [337](337-dp-discover.patch) | Query DisplayPort capabilities on a 5 V PD source contract (Codex) | 65e868765 |
| [338](338-dp-mode.patch) | Negotiate DP assignment D and track Attention (Codex) | d773594a8 |
| [339](339-typec-display-session.patch) | Identify DisplayPort sessions and guard power transitions (Codex) | cb06799e8 |
| [340](340-xhcid-phy-mappings.patch) | Release temporary platform mappings in xhcid (Codex) | 45abcf905 |
| [341](341-xhcid-display-lease.patch) | Share Type-C PHY 0 with one display client (Codex) | 018b75e8a |
| [342](342-powerd-register-mappings.patch) | Bound the lifetime of RK3399 register windows (Codex) | 144764260 |
| [343](343-powerd-dptx.patch) | Control Cadence DisplayPort clocks through the power scheme (Codex) | 1a681936c |
| [344](344-rk3399-display-probe.patch) | Probe the RK3399 transmitter and train the USB-C display link (Codex) | 72309ee75 |
| [345](345-powerd-vopl-mirror.patch) | Borrow VOP Lite scanout for a connected DP client (Codex) | f329e29a3 |
| [346](346-rk3399-dp-mirror.patch) | Drive an RGB8 mirror with the Cadence transmitter (Codex) | c48ebe6be |
| [347](347-rk3399-wake-observations.patch) | rk3399-powerd: preserve wake observations across suspend cleanup (Codex) | 1d81e92fc |
| [348](348-rk808-ldo-selectors.patch) | RK808 fixed regulator selectors (Codex) | 2c6a68383 |
| [349](349-rk808-sleep-settings.patch) | RK808 suspend programming and restoration (Codex) | c5acde6c6 |
| [350](350-sd-read-only-dma-probe.patch) | Make SD insertion a read-only operation (Codex) | 6688fb268 |
| [351](351-resume-watch-errors.patch) | Expose failed reads of the kernel resume counter (Codex) | c4969e2ea |
| [352](352-mmc-resume-recheck.patch) | Only resume MMC transfers after verified recovery (Codex) | 151feb110 |
| [353](353-sd-recover-card.patch) | Resume the DesignWare SD host and handle card exchanges (Codex) | bd99e5cd2 |
| [354](354-suspend-inhibitor-guard.patch) | A driver guard for short operations that cannot span suspend (Codex) | bfb472964 |
| [355](355-mmc-suspend-holds.patch) | Protect active SD and eMMC requests from suspend (Codex) | e8b18c1ad |
| [356](356-owned-mmio-region.patch) | Share bounded register windows across drivers (Codex) | 54a8be169 |
| [357](357-spi-transfer-errors.patch) | Report SPI FIFO, busy and clock failures (Codex) | 553ed9dbd |
| [358](358-spi-nor-resume.patch) | Recover SPI1 flash state on resume and guard erase through verification (Codex) | 996dc2b87 |
| [359](359-mmc-block-range.patch) | Check the full byte or sector range before sending MMC commands (Codex) | 0e04a1848 |
| [360](360-partition-device-size.patch) | Check GPT and MBR partitions against the current disk length (Codex) | f632522a0 |
| [361](361-device-power-guard.patch) | Share a driver suspend hold across overlapping requests (Codex) | 0ebedc839 |
| [362](362-pcid-channel-claims.patch) | Keep PCI channel ownership independent of metadata handles (Codex) | 2b4c407d4 |
| [363](363-pcid-power-restore.patch) | Re-establish the RK3399 PCIe root and verify all function mappings (Codex) | ab3c870e3 |
| [364](364-pcid-try-config.patch) | Let driver clients handle failure when reading a PCI register (Codex) | c43ba36b7 |
| [365](365-ring-dma-extent.patch) | Validate complete DMA requests in the shared disk ring (Codex) | a66bc44e6 |
| [366](366-nvme-write-fua.patch) | Request persistent completion of NVMe writes without a flush API (Codex) | 1261945c2 |
| [367](367-nvme-buffered-io.patch) | Keep one buffered NVMe transfer in flight per staging buffer (Codex) | f6cbe6e33 |
| [368](368-nvme-system-resume.patch) | Restore legacy INTx NVMe controllers after system suspend (Codex) | 377d36871 |
| [369](369-mali-system-resume.patch) | Keep Mali render files usable across a system suspend (Codex) | 9f16f74fc |
| [370](370-ohci-phy-clock.patch) | Check the RK3399 USB2 clock before reading the controller (Codex) | f72b577bb |
| [371](371-ohci-system-resume.patch) | Restore OHCI and EHCI before handling the first event after wake (Codex) | b89d22a5c |
| [372](372-pci-dma-window.patch) | Reject stale PCI BAR mappings following a device power transition (Codex) | 86fd0eaf4 |
| [373](373-pcid-device-memory.patch) | Preserve device memory attributes on PCI mappings (Codex) | f0dfe3900 |
| [374](374-ohci-pci-hosts.patch) | Exercise OHCI and EHCI via pcid on AArch64 (Codex) | 7fa4cf442 |
| [375](375-ohci-completion-status.patch) | Confirm each USB host receives a real completion interrupt (Codex) | ab9b1e2a5 |
| [376](376-intx-cq-recheck.patch) | Let the root disk progress while another INTx handler waits on I/O (Codex) | 5e00773a2 |
| [377](377-pci-irq-open.patch) | Report PCI interrupt routing and allow polling when unavailable (Codex) | 9b01b7096 |
| [378](378-xhci-reset-ready.patch) | Wait for xHCI readiness before programming queues (Codex) | a2af8d188 |
| [379](379-xhci-child-errno.patch) | Preserve the class driver launch error in xhcid (Codex) | 044221661 |
| [380](380-xhci-resume.patch) | Restore the xHCI host after a system suspend (Codex) | 571293278 |
| [381](381-xhci-pci-irq.patch) | Enable AArch64 PCI xHCI completion interrupts (Codex) | 4020b5894 |
| [382](382-input-last-close.patch) | Release held keys and mouse buttons on producer close (Codex) | 065d33e40 |
| [383](383-input-caps-snapshot.patch) | Keep Caps Lock LEDs consistent with inputd after reconnect (Codex) | c17203125 |
| [384](384-hid-detach.patch) | Handle device removal while reading HID reports (Codex) | 09b344a47 |
| [385](385-resume-gate.patch) | Protect a serialized driver event loop across suspend (Codex) | 28c6ea64d |
| [386](386-wifi-resume.patch) | Recover the Wi-Fi card before requests, interrupts and polls (Codex) | e4d6a2afe |
| [387](387-audio-resume.patch) | Restart audio without dropping a live DMA buffer (Codex) | a58dc4369 |
| [388](388-bluetooth-resume.patch) | Serialize Bluetooth restore and retire the voice UART reader (Codex) | ee8f9a77a |
| [389](389-dptx-hold.patch) | Keep the display domain awake while the transmitter is leased (Codex) | a5d0a6a87 |
| [390](390-tcphy-close.patch) | Retain the correct pending USB-C display lease release (Codex) | 92e429b37 |

### Review note for 298

The serial log showed FUSB302 timeouts in READ with IPD 0 and STOP
with IPD 3. A delayed poll can issue either operation and abort it in
the same iteration. Renew the timeout when a phase or FIFO chunk
completes. The worst case now includes a separate wait for each chunk.
Check both powerd and audiod, which share this file. The
[host regression](../../../tests/rk3399_i2c.rs) exercises delayed and
stalled hardware. A board soak is still needed to establish whether
this accounts for the observed USB-C resets.

### Review note for 299

When building a standalone crate, setting `RUSTFLAGS` overrides the target
flags that Redoxer supplies. This dropped AArch64 unwind support during
a clean build. Append the custom random backend selection to the same
variable as the surrounding build. Please check that direct builds retain
the `RUSTFLAGS` fallback and that redox-slot still uses the initfs random
source. The [Makefile test](../../../tests/test_image_sources.py) exercises
both environments. The standalone executable linked with the fresh
GCC 13 prefix and the matching Cookbook change.

### Review note for 300

The overlay is normally absent and the binary uutils package in the
minimal and desktop profiles lacks sync. Neither condition should leave
a failed unit in the boot log. A six-CPU boot no longer reported either
failure. Please verify that adding an overlay still installs its files,
failed copies still propagate and the full installation still runs sync.
These are Ion commands.

### Review note for 301

The virtual board has no audio by default. Starting audiod there failed
before it could send the scheme handle. Check the namespace after
dependencies complete, including the RK3399 driver. A directory error
is reported and preserves the previous behavior. Please review provider
ordering for other architectures and late devices. This condition runs
once at startup. QEMU skipped audiod with no hardware, and a temporary
one-shot service conditioned on the existing sys scheme printed its
marker. The physical audio path still needs a boot with these units.

### Review note for 302

Please review the RK3399 wake routing and suspend error handling.
TF-A enables GPIO wake in CFG4 while entering sleep. GPIO0_A5 also
has its own falling-edge enable in CFG1. Retain the GPIO bank IRQ,
restore the original key bits and LED on return and check the key
again immediately before requesting suspend.

The foreground --check-wake command checks the live DT, leaves GPIO
read-only and verifies CFG1 before and after. On the Pinebook Pro
it returned 0x0 -> 0x20 -> 0x0 with no change to resume_count.
Simulated register tests cover a held key, failed readback, all three
GPIO modes, peer changes and preservation of existing enables. The
actual wake from deep suspend still needs an attended test.

### Review note for 303

Please review the source and sink transitions around suspend. After
stop() the driver could be in Source indefinitely with VBUS off.
Resume now retains a verified live charger or restarts detection,
including when the kernel rejects the suspend. Never restore a cached
output decision when a different device could be attached.

Built for aarch64-unknown-redox. Simulated FUSB302 tests cover both
orientations, retained and lost state, accessory and charger substitution
and a failed power register write. Please check an attached USB device
and a charger through separate suspend cycles on hardware.

### Review note for 304

Please review the new root-only pci-irq operation, including its
small wire format and host bridge matching. The ACPI interpreter
already resolves both direct and link-object routes. The request uses
PCI pin numbering, then maps it to the AML Pin type. Secondary bus
swizzling is outside this change.

The request codec has host tests. On AArch64 QEMU virt, acpid returned
GSI 36 for INTA in slot 1 and GSI 38 for the same device in slot 7.
The next patch consumes these routes without blocking pcid on AML.

### Review note for 305

Please review the client-side lookup and the use of the kernel's
MADT GIC phandle 0. Asking from the client keeps pcid available for
PCI configuration access during AML execution. A device tree route
still takes precedence. The preceding patch supplies the acpid call.

On QEMU virt with ACPI the NVMe controller previously timed out on
namespace initialization. Both GICv2 and GICv3 now boot a persistent
disk, pass two CPU park cycles and reach a timed shell command. Slot 1
uses GSI 36 and slot 7 uses 38. Device tree boot passed with slot 7.
This covers root-bus devices with an available interrupt line.

### Review note for 306

The PCI probe reached an unimplemented MSI-X allocator on AArch64.
With MSI-X disabled, VIRTIO 1.2 sections 4.1.4.5 and 4.1.5.4 describe
one read-to-clear ISR for all queues and configuration changes.
Read it before acknowledging the IRQ scheme. A manual queue's
listener needs a wake on any queue completion, so both net queues
check for work. Keep the existing MSI-X path on x86.

Built virtio-blkd, virtio-netd, virtio-gpud and virtio-fsd for AArch64.
On QEMU virt the first three ran together, booted RedoxFS, obtained
a restricted DHCP lease and reported a 1280 by 800 display. Six CPUs
passed with DT/GICv3 and ACPI/GICv2. The latter used disk slot 7.
This run used distinct interrupt lines. Sharing one line between
PCI functions also needs IRQ scheme support. No x86 runtime or fsd
mount test is included in this result.

### Review note for 307

Use the opt-in phandle interface from kernel patch 105. A PCI
function may be routed to the same line as a different PCI slot.
Drivers using INTx must return the IRQ count even if another
function issued the interrupt.

Under QEMU virt with six CPUs, the ACPI route for slots 1 and 5
was GSI 36, shared by virtio-gpu and virtio-blk on GICv3. Slots
2 and 6 shared GSI 37 for virtio-net and NVMe on GICv2. Verified
display, DHCP, persistent root and a timed shell wakeup in each.
Also tested DT on both controllers. No board hot-unplug test.

### Review note for 308

This permits attended testing of the GPIO power key with a second
wake source. Keep the timer opt-in. Validate the count before
touching registers, check writes and undo changes on every return
path. TF-A uses the low frequency source in power mode, so one
second corresponds to about 32768 ticks.

Host register tests cover invalid counts, an occupied timer, failed
writes, other bits changing and TF-A clearing CFG4. A temporary
foreground check on a Pinebook Pro set the count from 0x5dc0 to
0x50000 and CFG4 from 0 to 0x400. Independent reads confirmed both
original values afterwards. No actual sleep was attempted. Timing
and wake under TF-A still need an attended hardware test.

### Review note for 309

A Pinebook Pro on external power returned 100% at 4.82 to 4.87 V.
Its device tree specifies 4.35 V. The CW2015 had UPDATE_FLG clear.
This does not establish the state of the physical pack or wiring.

Resolve the I2C gauge's monitored-battery link and use the original
Pinebook Pro design limit if the link is absent there. Surface the
voltage, profile flag and an error for readings above that limit.
Discard the last charge estimate in this case. No profile is written.

Verified the parser on the pinned Pinebook Pro DTB and with an
unrelated second battery. Host I2C tests replayed the 4,815,950 uV
sample, a configuration without UPDATE_FLG, valid discharge and
recovery after a stale estimate. Cross-built for AArch64. The new
daemon has not replaced the one on the machine.

### Review note for 310

Resolve the FUSB302 at I2C4 address 0x22 before driving the
Pinebook's hardwired VBUS switch. A connector description only
authorizes a single fixed 5 V sink capability within the board limit.
Report the CC advertisement only for an idle sink with VBUS present.

The AArch64 driver compiled. The simulated FUSB302 and the pinned
Linux board DTB pass the host checks. Separate malformed DTs cover
disabled ports, incorrect buses, duplicate connectors and oversized
properties. This change does not transmit a PD message. Charger
levels have not yet been sampled on this laptop.

### Review note for 311

This is a sink-only experiment for boards with a single validated 5 V PDO.
It leaves the default DRP mode alone. The policy lives in pd.rs. The
FUSB302B transport uses the controller's automatic GoodCRC and retry
logic, disables role swaps and exits on malformed packets or timeout.
The reported contract is diagnostic. No battery parameters are changed.

From drivers/power/rk3399-powerd, run `rustc --edition=2021 --test
tests/typec.rs -o /tmp/pbp-typec && /tmp/pbp-typec`. All 16 tests
passed, including both CC pins, CRC checks, retry and ID limits, missed
replies, suspend and controller errors. The AArch64 daemon built in
release mode. A six-core QEMU boot of the resulting minimal image
passed. QEMU has no FUSB302. Check bus timing, the analyzer trace and
VBUS on the board before considering wider use.

### Review note for 312

Please review the ESP marker and legacy behavior in redox-slot.
An optional REDOX_SLOT_DISK in redox/env follows the existing
bootloader environment path. The status, install and mark-good
commands can now distinguish which disk the slot letter refers to.
Existing installations can still boot with a single untagged ESP.

The identity tests cover duplicate IDs, reversed enumeration,
malformed tags and preserving overrides at migration. With two
NVMe disks in AArch64 QEMU, a trial on the second disk confirmed B
and an explicit mark-good on the first disk was refused. Migration
on physical hardware has not been exercised with this change.

### Review note for 313

Please review the checks for interrupted migrations. A third Linux
filesystem partition alone was enough for the old code to treat it
as an unfinished slot B. This patch checks both names, adjacency
and the expected end, and validates the GPT bounds before writing.

Nine native redox-slot tests passed. On an AArch64 QEMU scratch
disk, I stopped the guest after the GPT rewrite. The next initfs
recognized the pair, completed the clone and preserved an unrelated
ESP override. The copied filesystem booted and confirmed itself.
The experiment did not modify any physical media.

### Review note for 314

Please review the final readback of an installed or migrated root.
Installing over a previously used volume left 118 new headers and
138 older headers in the ring. The older system had the highest
generation. The command reported success but the copy would not open.

The slot tool pins 581378a4. Drop its explicit invalidation when the
formatter includes the separate RedoxFS change in patch 25. Keep
the checks before a trial. They test identity and boot file metadata
and do not check every data block or guarantee power-loss durability.

All ten host tests passed. A six-CPU AArch64 guest replaced slot B
and booted the verified clone. Another guest resumed an interrupted
migration and booted its copy. No physical storage was modified.

### Review note for 315

Please review the merge of existing home directories and machine
settings during installation. A private directory previously inherited
the mode of the image's skeleton. Read errors and failed replacements
could leave user files out of a trial without failing the install.

The host regression reproduced mode 0755 instead of 0700. It now checks
the mode, image exclusion, a missing optional path, invalid names,
a lookup failure and a conflict with a nonempty directory. All eleven
host tests passed. A six-CPU AArch64 update kept its marker and booted
the new slot. Special files remain excluded. A running tree can still
change while being read, so this is not a consistent snapshot.

### Review note for 316

Please review powerd together with kernel patch 109. The live resume
count can advance even when a subsequent CPU restart fails. Use the
existing ResumeWatch to catch that case and keep the kernel error
visible to the caller. A refused request without a power cycle should
still leave panel link and clock alone.

The AArch64 image rebuilt and all 31 power driver host tests passed.
Those exercise the hardware helpers. They do not simulate a real
panel restore or an incomplete firmware resume.

### Review note for 317

Please review the GPIO bank route and the separate freeze endpoint
with kernel patch 112. An unavailable IRQ or missing kernel endpoint
must fail closed. Use only the GIC ID derived from the controller in
the device tree. No caller-supplied address or interrupt is accepted
through the power scheme.

The pinned board DTB gives SPI index 14 and GIC ID 46. A simulated
GPIO bank confirmed edge programming, release checks and restoration
on a failed register write. The PMU was unchanged. The AArch64 image
rebuilt. Six-core QEMU covered the kernel timer and synthetic IRQ path.
The GPIO bank may also signal other sources. Physical wake, backlight
restore and energy use still require board testing.

### Review note for 318

An error on LBA zero used to trigger another unbounded read during
partition discovery. Reproduce with the NVMe fault tests in
docs/storage.md. AArch64 QEMU returned status 0x281 twice and published
the failed disk before this change. With it, a complete error excludes
only that namespace. A timeout keeps the whole controller offline.

Please review retention of the interrupt handler and DMA allocations
until reboot. This avoids reusing pages while a late command can still
complete. Controller reset and recovery during regular I/O remain open.
Tested a four-second backing device delay, one bad namespace alongside a
readable sibling and a failing controller on either side of the root
controller in PCI enumeration order.

### Review note for 319

The old one-second wait could give up early on a slow drive or treat
an all-ones CSTS read as ready. Use the CAP timeout on reset and enable.
Limit this change to the driver's 4 KiB pages and two queue pairs.
A fatal flag may persist while disabling, so only reject it on enable.

Run the Rust tests in nvme/controller.rs with the storage harness.
QEMU AArch64 booted with MQES 127 and MDTS 5 under both ACPI and DT.
The observed queues had 64 and 128 entries. No CRTO extension or
recovery from an unreturned MMIO load is assumed.

### Review note for 320

The driver previously interpreted failed Identify data as a geometry,
could panic on a zero LBA size and used only four format index bits.
Check the command status before consuming DMA data. Keep the I/O queue
memory owned across a successful CQ creation followed by an SQ error.

Review the extracted Identify Namespace layout and host tests in
nvme/geometry.rs. The AArch64 guest skipped an extended LBA with eight
metadata bytes and read 4 KiB from a plain sibling. A separate run
repeated the mixed read error probe. Admin failure handling was checked
by inspection. The guest did not simulate rejected queue creation.

### Review note for 321

Please review the DMA read barrier alongside the existing write
barrier. Loading an entire completion first can combine the old CID
with the new phase. The target binary now loads a halfword at offset
14 and branches on the phase before dmb oshld and the CQE loads.

Verified both guest boots and the host readback of an A/B install on
QEMU with 128 KiB MDTS and MQES 127. An ACPI guest also booted with the
NIC and disk sharing INTx. QEMU cannot reproduce bus ordering on the
Pinebook Pro itself. See docs/storage.md for the objdump check.

### Review note for 322

This integration selects the exact library tree in the separate
pci_types review series. Please look at its three small diffs before
the vendored copy here. The local patch avoids unbounded capability
walks and invalid BAR sizes on a disappearing device. Remove the
override once a released dependency covers these cases.

Six mocked library tests, Clippy and documentation passed. The base
workspace built its AArch64 drivers and booted on QEMU with DT GICv2
virtio devices and an ACPI GICv3 shared NVMe and NIC interrupt.

### Review note for 323

A device can disappear between ID, header type and BAR reads.
Please review the reserved ID handling, header recheck and ROM mask
path. Avoiding duplicate bus numbers also bounds a scan through
bridges that refer to each other.

An AArch64 QEMU boot using ACPI passed with a GPU and virtio disk
sharing an interrupt. A DT guest booted after a secondary NVMe
controller returned an I/O error. These runs check ordinary
enumeration and do not simulate removal during a register read.

### Review note for 324

Please review the all-or-nothing policy for the single device behind
this host bridge. Stop all AXI accesses if the link leaves L0 during
the scan. Leave command decoding off until the function is claimed.
There is no I/O window. Do not map a BAR that cannot fit or read back.

The mock drops the link before every individual transaction in turn.
Other tests cover 32-bit and 64-bit BARs, alignment, malformed responses
and ignored writes. Cross-built pcid and checked both ACPI NVMe with
a delayed drive and DT virtio boots on QEMU. Physical Optane cold and
warm boot tests remain open. An L0 check cannot guarantee completion
once the CPU has issued a request.

### Review note for 325

Please review the assumptions for the RK3399 outbound window and reset
polarity. The legacy interrupt travels over a three-cell interface. The
fourth GICv3 SPI cell can be discarded only when it is zero.

The host tests use both the Linux and U-Boot Pinebook Pro trees and
synthetic negative cases. The AArch64 build and QEMU NVMe boot passed.
QEMU exercises the generic PCI path. Physical link training with these
changes still needs a supervised board run.

### Review note for 326

Please check whether other CW2015 boards can rely on the capacity
estimate with the profile flag clear. The power scheme now reports
unknown status, keeps the voltage and exposes the raw gauge byte.

Replayed the measurements with the adapter removed, including the
case where GPIO4_D0 remained low. The original report said full.
The updated driver passes the host tests and cross-build. Actual
cell voltage and the persistent DC indication need separate checks.

### Review note for 327

This gives a user a way to check a kernel or a settings file without
copying its contents out of the slot. Compare opens the partition
read-only. A single regular-file put also checks that the reopened copy
matches. A directory put checks the generation only.

Twelve host tests passed, including a final-byte mismatch beyond 1 MiB
and an unchanged generation after comparison. A QEMU AArch64 guest
read back a put before an install and compared the kept file afterwards.
On the Pinebook, a temporary build detected matching and different
files in slot A while running B. That check did not write the slot.

### Review note for 328

A parameter typo could turn a dry run into an actual migration.
The standalone slot manager now checks the complete option list
before looking for a disk. There are no new dependencies. All 13
host tests passed, including the misspelt dry run and ambiguous
image operands, and the AArch64 release build succeeded.

### Review note for 329

The installed driver stopped scaling both clusters on one STOP
timeout while reading the big cluster selector. It predates the I2C
progress deadline change. I do not know which condition caused the
timeout. This separate fix is confined to idempotent reads in cpufreq.

Run rustc --edition=2021 --test tests/cpufreq.rs from rk3399-powerd.
The simulated register tests cover a timeout before and after writing,
a persistent timeout, NAK, failed write, wrong readback and a later
thermal limit. All passed and the AArch64 driver built. A longer board
run is still needed.

### Review note for 330

This supports checking an update before putting it in the boot order.
Stage is a command so an older tool rejects it. Install still schedules
the trial after verifying the new root. Both require the default system
and no pending trial, as does put.

All 14 host tests passed. In separate AArch64 QEMU guests I ran
install and stage followed by compare and try. The staged guest still
reported the original default without a pending trial before try.
Both guests booted their new root and confirmed it.

### Review note for 331

On a Pinebook Pro at 49.5 MHz, phase zero failed with a CRC error and
the three other phases passed. The selected 180 degree setting worked
but the driver printed an empty signature. Reading the same sector via
the disk scheme returned 55 aa. Please review the final transfer and the
fallback to default speed. Cards without an MBR are still supported.

The host tests cover the observed phase pattern and a failed final
transfer. Cross-built the driver for AArch64. The initial observation
comes from the earlier driver.

### Review note for 332

A physical Pinebook Pro showed a question mark for the NVMe disk in
lsblk despite identifying a partition. A six-CPU AArch64 guest also
allowed a second data open of its mounted root. The fixed file table
outlives the original RedoxFS descriptor.

Please review the distinction between metadata and data opens and
the lifetime of a registered file. Host tests cover both orders of
conflicting opens, table replacement and pending requests. On QEMU
with ACPI and device tree, stat returned the disk and partition sizes,
conflicting reads returned ENOLCK, and reading an unused partition
succeeded. The physical observation is from before this change.

### Review note for 333

With a Redox NVMe root in QEMU, dd starting at the final byte of
the unused BIOS partition copied one byte and then failed. This change
uses the same byte read and partition clipping as other disks. DMA
requests retain their whole-transfer requirement.

The driver's six host tests passed. A six-CPU AArch64 guest returned
one byte and a successful EOF with the controller's transfer and queue
limits enabled. A second guest still skipped an unsupported namespace
and read the 4096-byte sibling.

### Review note for 334

Please review the device tree checks and the PD 2.0 request handling.
The source needs a real, switchable 5 V supply on GPIO1_A3. The only
accepted current is within both the source PDO and the Pinebook Pro
limit. Capability Mismatch can report a larger need in the maximum
field. It cannot authorize a larger operating current.

I ran the host policy tests and the power FDT tests using both the
Linux and U-Boot board trees. This patch does not arm the hardware.
A separate change connects the policy to the FUSB302 driver.

### Review note for 335

Please review the new root-only pd-source and pd-stop operations,
especially the FUSB302 measurement mux sequence and the switch-off
ordering. The 5 V source policy depends on the preceding profile
checks. The default port behavior stays unchanged. This is an
experimental, single-attachment mode for a passive cable and PD sink.

The host tests check the wire packets, both CC orientations, residual
VBUS, Ra, double Rd, rail faults, removal and I²C errors. The driver
cross-builds in the six-CPU AArch64 image. QEMU covers boot and timer
and interrupt wake, with no FUSB302 emulation. Physical electrical and
timing verification with an analyzer remains outstanding.

### Review note for 336

The first keyboard and mouse events could reach the reactor before the pending transfer was registered. On AArch64 QEMU I saw lost type 32 events, code 1. Please review the first-TRB ownership and waiter ordering, especially the AArch64 outer-shareable barriers. Two six-CPU PCI boots now passed graphical login, a mouse click and a 142-character terminal command verified independently from the serial console. The reproduction is in docs/verification of the port repository. Testing on a physical DWC3 controller remains open.

### Review note for 337

This adds a root-only dp-discover to the experimental source path. It
sends structured discovery messages through the existing FUSB302
session, with bounded retries and no automatic Enter Mode. Please check
the plug versus receptacle pin selection and invalidation on a new
contract. The daemon cross-built for AArch64. All 29 USB-C tests passed
on the host, including controller traces in both orientations. Physical
USB PD and display tests with a protocol analyzer are still needed.

### Review note for 338

Please review the two-object packet writer, mode-specific deadlines,
HPD processing and explicit exit handling. The port can only request
pin D so that the USB 3 lanes remain available. A configured state
indicates an acknowledged VDM exchange and says nothing about training.
This is root-only and opt-in after a valid source contract. The driver
cross-compiled and all 34 host tests passed, including both orientations
and rollover of the three-bit message ID. Analyzer validation is open.

### Review note for 339

Please review the power scheme ABI and sleep interlocks. A client observing the same CC polarity after a cable change needs an independent indication that the previous configuration expired. The identifier is local to the running power service. All 35 host tests pass including the emulated FUSB302 exchange. Cross-built for AArch64 Redox. No physical PD or display test yet.

### Review note for 340

Please review the lifetime of the DWC3 window in platform_daemon. The controller remains mapped while run serves the scheme. Failed probes and repeated orientation changes now drop their temporary windows. Built for aarch64-unknown-redox, cable churn on RK3399 still needs a board test.

### Review note for 341

Please review the new dp endpoint and register sequence. The controller remains the only owner of orientation and PHY resets. A root client can borrow the display lanes after powerd reports a configured two-lane mode. No display client runs at boot. Verified the AArch64 build and tests/tcphy.rs on the host, including timeouts, signed trims, both polarities, split reads, stale closes and unattended detach. AUX signalling and SuperSpeed coexistence still need hardware verification.

### Review note for 342

Please review the page offset handling in the power driver. It can now acquire temporary device windows repeatedly without leaking process mappings. I cross-built the daemon for aarch64-unknown-redox and ran the host regression suite. The suite emulates registers and does not exercise physical mappings.

### Review note for 343

Please review power/displayport and its ownership of CRU and GRF fields. The transmitter client is separate and does not run at boot. A powered-down or idle HDCP domain prevents access. No shared PLL is reprogrammed. The AArch64 driver builds and the simulated clock, HPD, PD and rollback tests pass. The real U-Boot DTB and a Linux tree with only the DP node enabled pass the provider checks. Physical clock and display operation remain unverified.

### Review note for 344

Please review the firmware ABI checks and separation from USB-C power policy. The driver is installed on AArch64 and runs only on explicit request. It needs the two preceding scheme interfaces and the separate rk3399-dptx-firmware recipe. Host register tests pass. The AArch64 binary validated the packaged firmware and stopped at the absent power service on six-CPU QEMU virt. Real hardware EDID and link training remain unverified.

### Review note for 345

Please review the VOPL output masks and clock decoder. The service already owns panel restore. This extends the displayport lease with panel inspection and optional output routing. No framebuffer or timing register is written. Cross-built and exercised on simulated registers including interrupted teardown. Real output and panel continuity tests are outstanding.

### Review note for 346

Please review transfer unit sizing and timing matching. Mirror mode is explicit, requires both exclusive leases and a running 1080p60 panel, and checks EDID and sink alignment. I cross-built for AArch64 Redox. The simulated tests cover packet bytes, both sync polarities, inadequate bandwidth and bounded EDID parsing. The live panel, external picture and USB coexistence still need testing on a protected connection.

### Review note for 347

Please review the ordering of the last key check, register reads and interrupt acknowledgement. Reading power/wake does not access hardware. A simulated key arriving during setup aborts the request and a post-resume EIO preserves evidence of the transition. AArch64 Redox builds and host register tests pass. The board still needs an attended deep-sleep test.

### Review note for 348

Please review the conservative treatment of LDO3 codes 13 and 14. RK808 rev 1.6 and the Linux regulator table disagree at 13. The Pinebook Pro uses 10. Running rails keep their original selectors. Host bus tests and the AArch64 Redox build pass.

### Review note for 349

Please check the scope of the test-only rails-off group on Pinebook Pro and the restore order on a failed entry. Simulated lost acknowledgements and ignored writes cover all changed registers in both profiles. The AArch64 driver builds. No new sleep test has been run on hardware.

### Review note for 350

Review the reduced IDMAC qualification on card insertion. Writes still use DMA for normal requests. The new standalone driver test rejects write commands during the probe and checks PIO fallback. The driver also cross-builds for AArch64. No media were changed.

### Review note for 351

The existing method still returns zero on failure. The additional operation preserves the error so callers can retry before performing hardware I/O. The host regression covers missing or invalid data, missed increments and wraparound.

### Review note for 352

Review the failure paths after PHY power loss, particularly a failed timing setup followed by another disk request. The host tests simulate generation changes and compare identities. The AArch64 driver builds. This change does not drain in-flight I/O before PSCI entry.

### Review note for 353

Please review the read-only DiskScheme accessor and stale-handle behavior during an exchange without a visible detect transition. The register model checks that no writes reach a swapped card. An attended resume with an idle test card remains necessary.

### Review note for 354

Pair with the AArch64 sys/suspend_inhibit change. The control is optional for older kernels. Review the retry window for EBUSY and error handling on drop. The host tests cover missing controls and the QEMU test exercises the driver guard with the new kernel.

### Review note for 355

The driver uses the new common SuspendLock. Earlier kernels without the inhibitor file still support generation checks. Please review the lifetime through reset and the synchronous DMA completion path. Cross-build and host controller tests pass. The physical tests precede this change.

### Review note for 356

Please review the checks around unaligned page boundaries and Send without Sync. The mock mapping tests cover unmapping once on drop, access widths, write protection and overflow. Bluetooth, graphics, MMC, SPI, power and Wi-Fi drivers cross-build.

### Review note for 357

This changes the polled SPI1 transport only. A stuck controller could stall the flash scheme or let a failed transfer look successful. RK3399 TRM SPI_ENR and SPI_BAUDR define the FIFO reset and divider rules. Run rustc --edition=2021 --test drivers/storage/rk3399-spinord/tests/spi.rs -o /tmp/spi && /tmp/spi. Five tests and an aarch64-unknown-redox release build passed. Hardware fault injection remains untested.

### Review note for 358

Please review the write failure paths separately from the byte transport. The driver's suspend hold spans an entire request, including error cleanup. Reinitialization retries on the next request without repeating an unsuccessful write. The tests under drivers/storage/rk3399-spinord/tests run with rustc --edition=2021 --test. All 14 passed and the release driver cross-built. Physical deep sleep, programming and power interruption remain untested for this revision.

### Review note for 359

This keeps address extension out of the advertised capabilities. The test harness in drivers/storage/rk3399-mmcd/tests/dwmmc.rs uses the real insertion sequence and stops after CMD9 for an unaddressable card. All 15 host tests and an aarch64-unknown-redox release build passed. No large physical SDUC card was required.

### Review note for 360

The change applies to all partitionlib users and requires SeekFrom::End(0). The driver-block adapter already implements it. Please review whether to expose a dedicated unsupported-entry-size error for GPT layouts other than the 128 bytes decoded by gpt 3.1. cargo test --locked -p partitionlib -p driver-block passed 12 tests. Also checked four Redox disk images and an A/B board image with the host library.

### Review note for 361

This optional wrapper is for queue-based drivers. It leaves the single-request API unchanged. cargo test --locked -p common --lib resume:: passed all six tests, including eight concurrent users. Also cross-built the NVMe driver. The release path is serialized with the next acquisition so the same file can never receive overlapping holds.

### Review note for 362

This affects the generic PCI scheme. Channel ownership needs to describe live drivers before restoring device state. A stat descriptor is never a claim. cargo test --locked -p pcid --bin pcid passed seven tests and the driver cross-built for AArch64 Redox.

### Review note for 363

This handles the root complex. Clients with mapped BARs must separately inhibit suspend and request configuration access before using them again. The bridge only routes INTx. Host pcid tests (10) and the Redox AArch64 cross-build passed. The mock covers identity, window, command readback and link failure. Actual PERST#, PHY and link recovery await hardware testing.

### Review note for 364

The new try_read_config lets a resumed client avoid BAR access when pcid cannot recover its controller. API users still choose when a configuration register is safe to read. The request and response types are unchanged. Four interface tests and ten PCI service tests passed. The NVMe client cross-build also passed.

### Review note for 365

The tests cover both sides of the partition and whole-disk limit, including the final valid block, a zero-length request and offsets outside the representable range. cargo test --locked -p driver-block --lib passed seven tests. The NVMe consumer cross-built.

### Review note for 366

This affects every nvmed client. There can be a throughput cost on drives with volatile caches. A future block flush API could permit batching. The command test, aarch64-unknown-redox build and six-CPU QEMU NVMe root boot with limited queues and mounted-access checks passed. Persistence through physical power loss was not tested.

### Review note for 367

The lock only covers buffered transfers. Nonblocking zero-copy clients keep their existing queue depth. Ten nvmed tests and an AArch64 NVMe boot with limited queues and the mounted-disk checks passed. A dedicated concurrent buffered-transfer stress test remains useful.

### Review note for 368

Please review guard lifetime through ring DMA and the order of PCI and
controller access. Requires the common suspend guard and fallible pcid
config read patches. QEMU virt with a mounted root passed two successive
TF-A SYSTEM_SUSPEND calls, new queue setup and sector reads, plus the
five probe fault cases. A physical link reset remains to be tested.
A timeout during recovery deliberately retains the DMA buffers.

### Review note for 369

Please check that the GPU domain powers up before register access on
the first ioctl and on a last close with no intervening job. Depends on
common::resume::DevicePower. Six host checks and the AArch64 Redox
build passed. The optional --client-test --wait-resume procedure still
needs an attended RK3399 wake.

### Review note for 370

Please review the clock and port readbacks for both companion pairs.
Requires the common MMIO window patch. Three host tests exercise the
masked writes, companion controllers and failure paths. Cross-built
for AArch64 Redox. A gated-clock test on physical hardware is pending.

### Review note for 371

Please check the ordering when an interrupt or a deferred transfer is
the first event after resume. The driver waits for DMA to stop before
dropping descriptors and invalidates old handles before port reuse.
Requires the common suspend guard and RK3399 PHY checks. Cross-built
for AArch64 Redox. The companion handoff needs a physical wake test.

### Review note for 372

Please review the memory BAR validation for 32- and 64-bit devices.
This builds on the fallible config read and NVMe resume changes.
Tests cover altered configuration and channel failure. An AArch64
QEMU guest with a mounted NVMe root passed two EL3 suspend cycles
and post-wake I/O.

### Review note for 373

Please review the matching of the map_bar offset to the physmap memory
type. This changes only explicit DeviceMemory requests. All 17 pcid
tests passed and the AArch64 Redox daemon cross-compiled.

### Review note for 374

Please review the PCI mapping lifetime, IRQ routing and resume checks.
Depends on the DMA window and device memory patches. On a six-core
QEMU virt guest, an OHCI keyboard completed Caps Lock LED requests
and an EHCI USB disk returned the expected first sector before sleep
and after two SYSTEM_SUSPEND calls. The IDs are deliberately narrow
until other controllers and DMA arrangements are tested.

### Review note for 375

Please check that the status sampled before clearing reflects actual
transfer completion. QEMU virt with two hosts on one line passed
keyboard output and USB disk checks in three successive generations,
including a distinct interrupt for each host. Sharing the line with
root storage is a separate dependency under investigation.

### Review note for 376

Please check the event ID reservation and timer lifetime in the local
executor. With NVMe, OHCI and EHCI all on interrupt 36, QEMU virt
stalled twice at exec of usbhidd. With just the updated nvmed in the
initfs, two boots completed including keyboard, USB disk, two PSCI
cycles and post-wake NVMe reads. Timer scheduling and NVMe unit tests
passed. This does not cancel hung I/O or synthesize completions.

### Review note for 377

Would a fallible variant of the legacy IRQ helper work for other polling drivers? This keeps existing callers intact. Tested malformed descriptors on the host and exercised real level-triggered shared and separate SPI routes with PCI OHCI, EHCI and NVMe in six-CPU AArch64 QEMU. Both USB hosts handled interrupts over two PSCI cycles.

### Review note for 378

Could we share this reset path between initial setup and controller recovery? The second reset previously went straight to CONFIG as soon as HCRST read zero. AArch64 cross-build and six-CPU QEMU desktop boot, keyboard input, pointer motion and terminal I/O passed. DWC3 still needs a board check.

### Review note for 379

Could xhcid preserve spawn errors the way ohcid does? We observed a failed HID launch even though the executable was installed. The old mapping discarded the cause. Cross-built on AArch64 and checked HID and mass storage class launches in QEMU.

### Review note for 380

Could you review cancellation and DMA ownership across a reset? The reactor retains outstanding transfers until it has stopped and reset the controller, then releases the senders so workers can exit. Recovery retains the existing scheme root. Host tests check that pending input releases the suspend inhibitor and stale requests retain DMA until halt. A six-CPU AArch64 QEMU PCI host re-enumerated a keyboard and SuperSpeed disk after two real PSCI calls. The board DWC3 path needs hardware testing.

### Review note for 381

The platform IRQ reactor can also serve the AArch64 PCI legacy line. Could you review the mask and pending-bit handling on shared interrupts? Six-CPU QEMU verified xHCI and a mounted NVMe root sharing a level-triggered SPI, including transfer completions after two PSCI wakes. Forced polling retained working input and storage on the same routing.

### Review note for 382

Could you review input ownership on driver exit? A guest probe pressed Shift, closed the original producer and its duplicate, then pressed A from a different keyboard. The existing scheme sent uppercase A without a Shift release. The change also keeps the other keyboard's Shift and a second mouse button down across disconnect. Four host tests, real scheme tests on one and six AArch64 CPUs and an Orbital keyboard swap passed.

### Review note for 383

Would a one-byte snapshot on the producer descriptor suit inputd? It needs no new path or namespace access. USB keyboards synchronize when attached and when they next send input. This also handles controllers lost across suspend. AArch64 QEMU saw initial LED reports 00, 02 and 00 on both OHCI and xHCI through two firmware returns. The previous driver reset the LED to 00 on the first wake. A direct scheme probe checked lock state and key translation on a new producer.

### Review note for 384

A host reset can disconnect the device while usbhidd is waiting on its interrupt endpoint. Treat ENODEV as an orderly end of input. A unit test distinguishes it from EBADF, EIO and unrelated errors. In a six-core AArch64 QEMU guest, both xHCI resets ended the old stream and the new driver accepted input after each wake.

### Review note for 385

A scheme call or interrupt can arrive before the first timer tick after wake. ResumeGate wraps DevicePower for drivers that serialize their requests, with a guard for setup and a callback for each new generation. It retries failed resets and propagates unreadable counts. Tests use file-backed controls and cover skipped generations, exact hold and release order, rate limiting, and failures.

### Review note for 386

The timer can lose the race with an IRQ or a scheme request. Check ResumeGate on all three paths and keep the link unavailable on a failed restart. Yield between long receive bursts. Unit tests check the subscribed route and MAC and a partially written connection request. The Redox AArch64 build passes. A live SDIO rejoin under traffic is outstanding.

### Review note for 387

Ignoring a PL330 stop failure could release the capture ring while it was still a DMA destination. Keep both buffers, reject channel faults and test the restart against simulated registers. Six tests cover ordering, stop and clear timeouts, capture faults, microphone and codec failures, and a successful retry. The AArch64 driver builds. Physical recording over suspend is still outstanding.

### Review note for 388

The background voice thread can outlive the controller while it owns an RX reference. Stop stale FIFO reads on both power-off and resume. Exercise both races with a paused reader and verify that a failed firmware restart can retry or be cancelled by an explicit power-off. All five host simulations and 15 driver tests pass. Headset and HID reconnection after actual suspend need hardware verification.

### Review note for 389

A DisplayPort client owns a mapped APB window while the power daemon owns its clocks. A direct system suspend can bypass the daemon's check. Tie a kernel hold to the clock lease. Eight fake-register tests check the hold on every access, including setup failures, rollback, a rejected hold and teardown. The Redox AArch64 build passes.

### Review note for 390

An old display client can outlive a PHY reset. With the current lease released while access is unavailable, a stale close must not overwrite the pending token. The extended worker test failed with EBUSY before the fix and passed 30 consecutive runs afterward. The four USB-C and DisplayPort suites pass 60 tests in total.
