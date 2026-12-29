# kernel downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `8f0e965e99856fc6215294663fa1a9d1018a7eb2`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-cpu-discovery-boot-interrupts-and-time.patch) | CPU discovery, boot, interrupts and time | 2fe77687b |
| [2](002-gicv3-delivery-and-controller-selection.patch) | GICv3 delivery and controller selection | 2fe77687b |
| [3](003-gicv3-registers-cpu-interface-and-sgis.patch) | GICv3 registers, CPU interface and SGIs | 2fe77687b |
| [4](004-designware-uart-and-serial-routing.patch) | DesignWare UART and serial routing | 2fe77687b |
| [5](005-device-tree-interrupt-decoding-and-fixtures.patch) | Device tree interrupt decoding and fixtures | 2fe77687b |
| [6](006-aarch64-arm-designware-watchdog-from-dt-serial-magic-keys.patch) | aarch64: arm DesignWare watchdog from DT; serial magic keys | c1821033f, a8521043b |
| [7](007-aarch64-reboot-10-s-after-fatal-kernel-errors-smp-max-cpus-boot-en.patch) | aarch64: reboot 10 s after fatal kernel errors; SMP_MAX_CPUS boot env | 38b818100 |
| [8](008-aarch64-fix-smp-lock-livelocks-and-lost-tlb-shootdowns-hang-diagno.patch) | aarch64: fix SMP lock livelocks and lost TLB shootdowns; hang diagnostics | e6f5169a4 |
| [9](009-hangdiag-detect-rk3399-via-root-compatible-log-firmware-clock-gate.patch) | hangdiag: detect RK3399 via root compatible; log firmware clock gates and USB PHY state | 45a02f51e |
| [10](010-aarch64-clean-invalidate-linear-map-alias-of-zeroed-frames-mapped.patch) | aarch64: clean+invalidate linear-map alias of zeroed frames mapped non-cacheable | c62a97405 |
| [11](011-aarch64-let-a-userspace-power-driver-handle-kstop-before-psci-syst.patch) | aarch64: let a userspace power driver handle kstop before PSCI SYSTEM_OFF | 9488a0245 |
| [12](012-scheduler-don-t-lose-sleep-wake-ups.patch) | scheduler: don't lose sleep wake-ups | 2f4b6b1df |
| [13](013-aarch64-make-instruction-fetches-see-newly-mapped-user-code.patch) | aarch64: make instruction fetches see newly mapped user code | b03a98289 |
| [14](014-aarch64-clean-code-written-through-external-aliases-diagnose-ec-0.patch) | aarch64: clean code written through External aliases; diagnose EC=0 | 09f5071ba |
| [15](015-aarch64-isb-after-ttbr-writes-flush-the-tlb-locally-on-switch.patch) | aarch64: ISB after TTBR writes; flush the TLB locally on switch | d2f6cd645 |
| [16](016-aarch64-userspace-device-tree-irqs-on-gicv3.patch) | aarch64: userspace device-tree IRQs on GICv3 | 65df2c333 |
| [17](017-serial-deliver-console-input-without-holding-com1.patch) | serial: deliver console input without holding COM1 | 79f98f5b0 |
| [18](018-don-t-tear-down-a-borrowed-address-space-under-an-address-space-lo.patch) | Don't tear down a borrowed address space under an address-space lock | c24348aa3 |
| [19](019-sys-optional-scheme-sys-uregs-aarch64-debugging.patch) | sys: optional /scheme/sys/uregs (aarch64 debugging) | 1f4a99a51 |
| [20](020-futex-key-private-memory-by-address-space-and-virtual-address.patch) | futex: key private memory by address space and virtual address | 7b5b6da62 |
| [21](021-sys-walk-the-frame-pointer-chain-in-scheme-sys-uregs.patch) | sys: walk the frame-pointer chain in /scheme/sys/uregs | 76b482c67 |
| [22](022-time-add-clock-process-cputime-id-and-clock-thread-cputime-id.patch) | time: add CLOCK_PROCESS_CPUTIME_ID and CLOCK_THREAD_CPUTIME_ID | a2b432f93 |
| [23](023-fix-per-cpu-time-accounting-in-scheme-sys-stat.patch) | Fix per-CPU time accounting in /scheme/sys/stat | 82bdc5661 |
| [24](024-aarch64-psci-system-suspend-and-cpu-parking.patch) | aarch64: PSCI system suspend and CPU parking | c22fe2711 |
| [25](025-sys-scheme-sys-resume-count-for-drivers-to-notice-a-suspend.patch) | sys: /scheme/sys/resume_count for drivers to notice a suspend | d356ffddf |
| [26](026-aarch64-suspend-report-the-whole-argument-as-written.patch) | aarch64 suspend: report the whole argument as written | 3affaa765 |
| [27](027-aarch64-end-the-process-on-an-serror-from-el0-instead-of-rebooting.patch) | aarch64: end the process on an SError from EL0 instead of rebooting | 17ffda061 |
| [28](028-futex-take-a-timed-out-waiter-off-the-queue.patch) | futex: take a timed-out waiter off the queue | 39360af7d |
| [29](029-pipe-give-the-write-end-an-o-wronly-description.patch) | pipe: give the write end an O_WRONLY description | 0d5d50933 |
| [30](030-fcntl-don-t-report-the-file-mode-in-f-getfl.patch) | fcntl: don't report the file mode in F_GETFL | afe381b03 |
| [31](031-proc-unmap-map-fixed-targets-before-locking-the-source-address-spa.patch) | proc: unmap MAP_FIXED targets before locking the source address space | ddacecd61 |
| [32](032-scheduler-never-drop-a-direct-switched-context-s-sleep-timer.patch) | scheduler: never drop a direct-switched context's sleep timer | 085b0280e |
| [33](033-event-poll-reports-always-ready-files-as-ready-always-unregister.patch) | event: poll reports always-ready files as ready; always unregister | 4b9f665ef |
| [34](034-pipe-each-pipe-its-own-inode-number.patch) | pipe: each pipe its own inode number | f93846de5 |
| [35](035-load-averages-in-scheme-sys-loadavg.patch) | Load averages in /scheme/sys/loadavg | 02afeb8e0 |
| [36](036-pipe-named-fifos-under-a-scheme-root-counted-ends-o-rdwr.patch) | pipe: named FIFOs under a scheme root, counted ends, O_RDWR | d44201ece |
| [37](037-aarch64-sys-sigreturn-so-signal-handlers-return-with-every-registe.patch) | aarch64: SYS_SIGRETURN, so signal handlers return with every register | 8242faec4 |
| [38](038-file-offset-read-write-lseek-are-atomic-per-description-poslock.patch) | File offset: read/write/lseek are atomic per description (PosLock) | 03eb0e4a4 |
| [39](039-aarch64-list-every-cpu-s-model-in-sys-cpu-fix-id-register-feature.patch) | aarch64: list every CPU's model in sys:cpu; fix ID-register feature tests | 71e57e3cc |
| [40](040-pipe-fpath-of-a-pipe-end-fails-enoent-instead-of-naming-the-scheme.patch) | pipe: fpath of a pipe end fails (ENOENT) instead of naming the scheme root | c0cb68740 |
| [41](041-lseek-on-a-pipe-or-fifo-fails-with-espipe.patch) | lseek on a pipe or FIFO fails with ESPIPE | 45a14fd6d |
| [42](042-mmap-copy-on-write-for-private-map-private-scheme-file-mappings.patch) | mmap: copy on write for private (MAP_PRIVATE) scheme file mappings | 3692805a3 |
| [43](043-fork-private-file-mappings-are-copied-not-re-shared-with-the-file.patch) | fork: private file mappings are copied, not re-shared with the file | 9c44ba793 |
| [44](044-fork-copy-only-writable-private-file-mappings-sync-the-icache-for.patch) | fork: copy only writable private file mappings; sync the icache for copies | c82159493 |
| [45](045-aarch64-count-interrupts.patch) | aarch64: count interrupts | e07800b1b |
| [46](046-irq-scheme-list-phandle-n-entries-fix-resuming-the-listing.patch) | irq scheme: list phandle-N entries; fix resuming the listing | c769dd368 |
| [47](047-aarch64-make-code-mapped-from-a-scheme-s-pages-visible-to-instruct.patch) | aarch64: make code mapped from a scheme's pages visible to instruction fetch | 1475d1699 |
| [48](048-proc-fd-n-dup-on-a-file-table-gives-that-file-description.patch) | proc: fd-N dup on a file table gives that file description | 4d3786998 |
| [49](049-timeout-a-timer-s-new-deadline-replaces-its-pending-one-drop-it-on.patch) | timeout: a timer's new deadline replaces its pending one; drop it on close | 815718cc8 |
| [50](050-fcntl-a-scheme-without-fcntl-enosys-does-not-veto-the-flag-change.patch) | fcntl: a scheme without fcntl (ENOSYS) does not veto the flag change | de3266326 |
| [51](051-event-registering-again-replaces-the-event-data-too.patch) | event: registering again replaces the event data too | e7f402c5b |
| [52](052-ptrace-syscall-stops-on-aarch64-through-a-proc-trace-handle-wip.patch) | ptrace: syscall stops on aarch64 through a proc trace handle (WIP) | 2e2cc20ea |
| [53](053-proc-a-trace-handle-maps-pages-of-the-thread-s-current-address-spa.patch) | proc: a trace handle maps pages of the thread's current address space | eafe4c1fa |
| [54](054-aarch64-hardware-breakpoints-watchpoints-and-single-step-for-trace.patch) | aarch64: hardware breakpoints, watchpoints and single-step for tracers | d3ffb6318 |
| [55](055-user-schemes-answer-waiting-requests-with-enodev-when-the-provider.patch) | user schemes: answer waiting requests with ENODEV when the provider is gone | 81e038dea |
| [56](056-aarch64-watchdog-reset-trial-boots-that-are-not-confirmed-in-time.patch) | aarch64 watchdog: reset trial boots that are not confirmed in time | dcd59aa61 |
| [57](057-aarch64-invalidate-only-what-changed-instead-of-every-core-s-whole.patch) | aarch64: invalidate only what changed instead of every core's whole TLB | 86ddd8c95 |
| [58](058-flush-the-scheme-s-own-mapping-changes-in-borrow-fmap-and-the-faul.patch) | Flush the scheme's own mapping changes in borrow_fmap and the fault path | f031b0502 |
| [59](059-proc-a-thread-ending-itself-exits-at-the-end-of-the-call-closing-i.patch) | proc: a thread ending itself exits at the end of the call, closing its handle | df66efe40 |
| [60](060-proc-mark-a-self-ending-thread-exiting-self-not-being-sigkilled.patch) | proc: mark a self-ending thread exiting_self, not being_sigkilled | 7fc5c1b9b |
| [61](061-proc-read-a-self-ending-thread-s-arguments-before-unmapping-its-st.patch) | proc: read a self-ending thread's arguments before unmapping its stack | 2eae18b91 |
| [62](062-aarch64-fire-the-timer-for-the-next-sleeper-not-only-every-10-ms-t.patch) | aarch64: fire the timer for the next sleeper, not only every 10 ms tick | a0a693f0a |
| [63](063-aarch64-interrupt-soon-when-a-sleeper-s-timer-registration-is-defe.patch) | aarch64: interrupt soon when a sleeper's timer registration is deferred | 99425de86 |
| [64](064-free-page-tables-emptied-by-an-unmap-only-after-the-tlb-flush.patch) | Free page tables emptied by an unmap only after the TLB flush | 4d6550302 |
| [65](065-aarch64-log-when-the-kernel-was-entered-and-userspace-starts-in-s.patch) | aarch64: log when the kernel was entered and userspace starts, in s since reset | 5a27d7da7 |
| [66](066-aarch64-clean-a-borrowed-code-page-for-instruction-fetches-once-pe.patch) | aarch64: clean a borrowed code page for instruction fetches once per sharing period | 3fb60b782 |
| [67](067-aarch64-persistent-kernel-log-across-warm-resets-scheme-sys-prevlo.patch) | aarch64: persistent kernel log across warm resets (/scheme/sys/prevlog) | a67f5a19e |
| [68](068-plog-do-not-hold-the-log-lock-while-starting-the-persistent-log.patch) | plog: do not hold the log lock while starting the persistent log | dd7d053bb |
| [69](069-fork-copy-private-fmaps-that-hold-private-page-copies-even-once-re.patch) | fork: copy private fmaps that hold private page copies, even once read-only | 3a47b180c |
| [70](070-plog-keep-the-header-clear-of-the-word-firmware-writes-on-reset.patch) | plog: keep the header clear of the word firmware writes on reset | deeacb538 |
| [71](071-watchdog-report-a-trial-boot-s-expiry-from-the-bsp-tick.patch) | watchdog: report a trial boot's expiry from the BSP tick | 5036fcb1d |
| [72](072-aarch64-a-really-empty-user-table-for-contexts-without-an-address.patch) | aarch64: a really empty user table for contexts without an address space | 2d88f81d7 |
| [73](073-user-scheme-map-call-head-tail-bounce-pages-writable.patch) | user scheme: map call head/tail bounce pages writable | db9f5f9f6 |
| [74](074-aarch64-emergency-reset-through-the-watchdog-before-psci.patch) | aarch64: emergency reset through the watchdog before PSCI | 5202c6d11 |
| [75](075-aarch64-diagnosable-non-fatal-serial-magic-reset.patch) | aarch64: diagnosable, non-fatal serial magic reset | 189468ba5 |
| [76](076-event-registration-readiness-to-its-own-queue-purge-on-unregister.patch) | event: registration readiness to its own queue, purge on unregister, merge | f5f152258 |
| [77](077-scheme-re-raise-event-read-while-requests-remain-after-a-read.patch) | scheme: re-raise EVENT_READ while requests remain after a read | 89dafa16e |
| [78](078-scheme-keep-the-caller-s-bytes-in-the-bounce-pages-of-a-write-back.patch) | scheme: keep the caller's bytes in the bounce pages of a write-back buffer | 9aa280b7f |
| [79](079-pipe-a-blocking-write-waits-until-all-of-it-is-written.patch) | pipe: a blocking write waits until all of it is written | 538b13d5b |
| [80](080-futex-event-never-leave-a-wake-deadline-behind.patch) | futex, event: never leave a wake deadline behind | 54ec3eb5a |
| [81](081-proc-hold-inspected-contexts-off-the-cpu-without-touching-their-st.patch) | proc: hold inspected contexts off the CPU without touching their status | c3ab43160 |
| [82](082-kill-threads-that-block-after-a-force-kill-reached-them-in-userspa.patch) | Kill threads that block after a force-kill reached them in userspace | 250bb2359 |
| [83](083-event-re-registering-a-pipe-drops-its-stale-queued-event.patch) | event: re-registering a pipe drops its stale queued event | f97d19dd4 |
| [84](084-context-wake-contexts-on-an-idle-big-core-rather-than-a-little-one.patch) | context: wake contexts on an idle big core rather than a little one | 1667fd994 |
| [85](085-context-move-a-context-preempted-on-a-little-core-to-an-idle-big-o.patch) | context: move a context preempted on a little core to an idle big one | 6b381afda |
| [86](086-context-an-idle-cpu-is-one-in-the-idle-state-whatever-its-queue-le.patch) | context: an idle CPU is one in the idle state, whatever its queue length | 2ea328884 |
| [87](087-sys-stat-little-to-big-migration-counters.patch) | sys/stat: little-to-big migration counters | d50b6d4e6 |
| [88](088-context-a-little-core-leaves-a-big-core-the-first-context-it-has-q.patch) | context: a little core leaves a big core the first context it has queued | b34ba6851 |
| [89](089-context-never-queue-a-context-on-a-cpu-outside-its-affinity.patch) | context: never queue a context on a CPU outside its affinity | db45e9e12 |
| [90](090-lseek-on-a-stream-whose-scheme-has-no-size-is-espipe.patch) | lseek on a stream whose scheme has no size is ESPIPE | d2b7d6930 |
| [91](091-pipe-an-open-fifo-reports-the-identity-of-its-file.patch) | pipe: an open FIFO reports the identity of its file | ea6b366bd |
| [92](092-proc-a-thread-s-cputime-handle-reads-its-cpu-time.patch) | proc: a thread's cputime handle reads its CPU time | 01b117ced |
| [93](093-sync-wait-with-plain-loads-before-retrying-a-taken-lock.patch) | sync: wait with plain loads before retrying a taken lock | 199ae1b9a |
| [94](094-memory-unmapping-skips-regions-no-page-table-covers.patch) | memory: unmapping skips regions no page table covers | 85fd85f47 |
| [95](095-aarch64-report-the-cpu-s-user-features-in-scheme-sys-hwcap.patch) | aarch64: report the CPU's user features in /scheme/sys/hwcap | 8eed1e37a |
| [96](096-event-a-timeout-applies-to-the-next-read-of-the-thread-that-set-it.patch) | event: a timeout applies to the next read of the thread that set it | 4255dec03 |
| [97](097-context-a-context-is-in-at-most-one-run-queue.patch) | context: a context is in at most one run queue | bb024b6e2 |
| [98](098-scheme-keep-the-detach-notification-once-a-scheme-asks-for-it.patch) | scheme: keep the detach notification once a scheme asks for it | ec8905b0b |
| [99](099-proc-a-context-killed-before-it-started-exits-at-its-first-instruc.patch) | proc: a context killed before it started exits at its first instruction | db9e0ba42 |
| [100](100-spurious-gic-ids.patch) | Skip special GIC IDs before dispatch (Codex) | 9149f027f |
| [101](101-gicv2-driver-completion.patch) | Complete GICv2 user interrupts locally (Codex) | 0728882fc |
| [102](102-psci-boot-mpidr.patch) | Restart suspended CPUs at their firmware MPIDRs (Codex) | 57879d012 |
| [103](103-guard-suspend-requests.patch) | Require explicit sleep and test CPU parking independently (Codex) | 530f4522e |
| [104](104-soft-float-context.patch) | Keep the soft-float ABI while switching AArch64 FP state (Codex) | c97447bf6 |
| [105](105-shared-phandle-irq.patch) | Share phandle IRQs and wait for each participating driver (Codex) | fc6d41e55 |
| [106](106-dt-irq-index.patch) | Keep high virtual IRQs distinct through dispatch and shared ACKs (Codex) | aceaaa048 |
| [107](107-aarch64-high-irq-stats.patch) | Include high GIC interrupts in kernel CPU and system totals (Codex) | 8b14c332d |
| [108](108-irq-controller-dirs.patch) | Open listed IRQ controller directories by full phandle (Codex) | 468b75cc5 |
| [109](109-suspend-partial-return.patch) | Report CPU and local interrupt restore failures (Codex) | 80b252c00 |
| [110](110-park-ipi-admission.patch) | Close admission on a missed CPU park request (Codex) | 1200bccb7 |
| [111](111-late-cpu-off.patch) | Restart CPUs that finish powering down during error recovery (Codex) | 2c58ec48a |
| [112](112-timed-light-sleep.patch) | Wait in WFI with a bounded timer and optional SPI wake (Codex) | a15bd4853 |
| [113](113-sys-stat.patch) | Support metadata lookups on write-only sys files (Codex) | 40bf6b046 |
| [114](114-aarch64-suspend-inhibit.patch) | Coordinate CPU parking and driver operations (Codex) | 609988833 |
| [115](115-diagnostic-pl011.patch) | Select the correct lock-free status register on PL011 and DesignWare UARTs (Codex) | 3ef84ec37 |
| [116](116-wait-for-idle.patch) | Let short driver activity settle before AArch64 suspend (Codex) | dbe53b8cd |
| [117](117-freeze-deadline.patch) | Avoid periodic timer wakes during deadline-only light sleep (Codex) | a3b845fea |
| [118](118-freeze-irq.patch) | Wake directly on a selected local SPI during light sleep (Codex) | 4295970a2 |
| [119](119-fork-grant-snapshot.patch) | Keep the fork grant list stable while sibling threads remap buffers (Codex) | 265d4d527 |

### Review note for 100

A six-CPU QEMU virt boot printed 47 unexpected IRQ 1023 messages before
the shell test completed. Please check that returning from the spurious
path skips EOI, accounting and handler dispatch. The early return is
specific to 1020–1023, preserving unexpected interrupt reports for
unmapped sources. Boot with GICv3 and repeat the SGI and timer tests
to catch a lost real interrupt.

### Review note for 101

In two six-core GICv2 NVMe boots the guest stalled at controller or
namespace identification. A single core reached the shell. Masking the
SPI before local EOI and unmasking on user acknowledgement restored
three consecutive six-core boots, all with SGI and timer checks.
The GICv3 path is independent and still passed. Compare the
[Linux distributor writes](https://github.com/torvalds/linux/blob/master/drivers/irqchip/irq-gic.c#L167-L202)
for the one-bit mask. Please review device ordering at EOI and unmask,
edge sources and closing a driver handle with an interrupt outstanding.
Physical GICv2 testing is outstanding. The Pinebook Pro uses GICv3.

### Review note for 102

Please review the source of CPU addresses used for PSCI. On GICv2
all five secondary CPUs reached stage 2, but AFFINITY_INFO returned
ON for every target. Only the GICv3 driver publishes gic_affinity.
Use the immutable PSCI address from CPU_ON at boot, and preflight
the resume slots before parking so an allocation failure cannot
strand a core.

With the companion park-test change, a six-CPU QEMU virt guest
completed two CPU_OFF/CPU_ON rounds and a timed userspace sleep on
both GICv2 and GICv3. No SYSTEM_SUSPEND was issued.

### Review note for 103

Please review the suspend scheme ABI. The original path treated an
unrecognised string as a request for system sleep. Reject malformed
input first and accept the options sent by earlier powerd versions.
Only enable the legacy progress LEDs on the matching machine.

The park-test operation now runs even on firmware without system
suspend. On QEMU virt with the companion MPIDR fix both GIC versions
completed two rounds with five of five secondary CPUs restarted and
resume_count still zero. The kernel request parser includes host tests.
This checks the CPU path only. Device wake needs a board test.

### Review note for 104

Please review the compiler boundary around FP save and restore.
Assembler-local FP and SIMD instructions keep generated code on the
kernel's soft-float ABI. The existing zeroed context buffer provides
valid initial FP state and removes the pre-start inspection panics.

The target-feature ABI warnings disappeared. In the generated code,
FPCR and FPSR use offsets 516 and 512. A static userspace probe checked
both halves of Q0 through Q31 and nonzero FPCR/FPSR across 1,000 yields.
It reached BRK 0x600d on six-CPU GICv3 DT and GICv2 ACPI guests. The old
kernel also passed the yield probe. It tests preservation on return,
not initial state before a thread runs.

### Review note for 105

On QEMU virt the PCI interrupt pins of slots 1 and 5 both route to
GSI 36. Opening the second phandle used to fail with EEXIST. Keep
the existing path exclusive and allow drivers to append /shared.
Serialize reservation and release against changes in the owner set.
A late joiner owes no ACK for an interrupt already in flight.
Coalesce duplicate replies and finish the interrupt when the last
outstanding owner replies or leaves.

Tested on six AArch64 CPUs with the companion PCI client change.
GPU and block shared GSI 36 with ACPI and GICv3. Network and disk
shared IRQ 37 with DT on GICv2 and GICv3. The storage, display,
DHCP and serial checks completed. Closing a driver mid-interrupt
was not induced. A driver must service the line even when it was
another device that raised it.

### Review note for 106

A 288-line QEMU virt GIC exposes real IRQs beyond the previous 224
scheme slots. Index the counters and handles by virtual IRQ all the
way through registration, notification, ACK and close. The raw x86
vector APIs still use eight bits. Check the GICv2 translation bounds
before enabling a line.

On six AArch64 CPUs, injected IRQs 223, 224, 255, 256 and 287 were
delivered to two owners, held until the last outstanding owner closed,
then delivered again to the remaining driver. A new driver received
only subsequent counts. Invalid PPI and SPI values were rejected.
Both GIC versions passed with device-tree and ACPI discovery. The
GICv3 test also observed the active and enable bits independently.
No high interrupt was injected on physical hardware.

### Review note for 107

The AArch64 entry path discarded IDs above 255 before the per-CPU
statistics call. Size the device-tree counters to match the interrupt
table and count by virtual ID when mapped. Kernel-only interrupts
remain part of the total, independently of scheme notifications.

On six emulated cores the guest read /scheme/sys/irq and /scheme/sys/stat
before and after injecting IRQs 223, 224, 255, 256 and 287. The individual
counters in both views rose by exactly three for each IRQ. Tested on
GICv3 with a device tree and GICv2 with ACPI.

### Review note for 108

Opening a controller listed under /scheme/irq could fail because the
bare name was parsed with its prefix or compared to a controller index.
Keep the complete firmware ID through lookup, stat and fpath. The
scheme accepts device-specific child addresses and has no fixed list
of children to return.

The six-core GICv2 device-tree and GICv3 ACPI guests enumerated, opened
and inspected the controller directory and rejected overflowing IDs and
incomplete CPU names. The same tests then delivered and acknowledged
all five shared high IRQs.

### Review note for 109

Please review the return value after a successful firmware resume.
Secondary restart counts previously affected only park-test. A real
suspend could return success with missing CPUs. Keep incrementing the
live resume count once firmware returns, as drivers may already have
lost their state. Report EIO to the writer on an incomplete restart.
Use the raw console for early local GIC and timer diagnostics.

Two park-test cycles restored five of five secondary CPUs each time on
both QEMU virt GICv3 with DT and GICv2 with ACPI. The system resume
counter remained zero. System power-down and physical restart failures
still need hardware testing. See the separate powerd companion.

### Review note for 110

A delayed park IPI could previously race the BSP's recovery pass and
power a CPU off after the BSP had already decided it was still on.
Please review this per-CPU rendezvous. The BSP either grants all
arrivals permission to call CPU_OFF or cancels the entire round. A
handler that has already arrived releases its own slot. The next
request refuses to start while any such handler remains outstanding.

Host tests cover early, late and duplicate arrivals. Both six-CPU
QEMU guests passed normal cycles and a separate kernel that withheld
CPU 1's first response. The latter returned EBUSY before CPU_OFF,
then completed two cycles. This covers a late interrupt. A firmware
call that stalls after the grant needs separate recovery handling.

### Review note for 111

Please review recovery after a committed park. The previous single
pass could skip a CPU that was still running and then went OFF during
the wait. Preallocate the resume context and result per secondary.
During the bounded recovery window, allow 20 ms from each OFF report
before CPU_ON. This also removes the 16-CPU limit on diagnostics.

Delaying CPU 1 by 1.3 s in a test kernel left it offline before this
patch. With the change, both QEMU GICv2 and GICv3 recovered all five
secondaries after the timeout and completed two subsequent cycles.
A permanently stalled firmware call can still exceed the two-second
recovery window. Further suspend is refused while a CPU is missing.

### Review note for 112

Please review this diagnostic separately from deep sleep. The caller
must give a one to ten second bound and can supply a shared GIC ID.
The BSP raises the timer priority while the PPI is disabled and
temporarily masks ordinary IRQ delivery. It observes the requested
SPI without acknowledging it. The result leaves resume_count unchanged.

Timer, injected SPI 287 and repeat timer waits passed on six-core
QEMU virt with both GIC versions and both ACPI and device tree. A
one-core guest passed without an AP trampoline. The accompanying QEMU
test lives in the port repository. The command parser has host tests.

The system does not quiesce DMA or userspace before parking. Keep
this opt-in and short. Energy use, actual board wake and a wedged
firmware call are outside the coverage of this test. An older kernel
can enter deep sleep on unknown sys/suspend input, hence sys/freeze.

### Review note for 113

On a Pinebook Pro, test -e failed on an existing control that root
could write. The same problem affects update_time_offset and kstop
on other architectures. The change leaves reads and access control
alone and keeps lazy snapshots for readable files.

On AArch64, verify as root that stat /scheme/sys/kstop succeeds with
mode 0200 and size zero. Do not write to it. An automated test on this
port checks three other write-only resources and a live counter before
timed sleep. It failed before the patch and passed on both GIC versions
with six virtual CPUs.

### Review note for 114

Please review the lifetime of the sys/suspend_inhibit hold and the use of EBUSY on both sides of the transition. A six-CPU QEMU test with GICv2/ACPI and GICv3/DT checks two holds, descriptor duplication, last close and two subsequent park cycles. The light sleep regression also passes. No claim of board deep sleep is made.

### Review note for 115

With TF-A v2.16.0 on six QEMU virt CPUs, logging around SYSTEM_SUSPEND used 42,941 ms of counter time in the first cycle. After the change two cycles took 1 ms and less than 1 ms, all five secondary CPUs returned twice and the mounted NVMe tests passed. The virtual platform wakes immediately. Physical deep-sleep wake and the Pinebook UART return path still need independent checks.

### Review note for 116

Please check the race between the final release and a new hold, as
well as the timeout path. Requires the AArch64 suspend inhibitor.
The host tests cover nested holds and cancellation. On QEMU virt,
held and duplicated descriptors still blocked parking, while two
firmware sleeps with an active USB keyboard and disk completed.
Physical deep sleep remains unverified on this revision.

### Review note for 117

With a one-second timeout, QEMU virt used to enter WFI 49 to 50 times. The new timer path did so once before and after a wake-SPI cycle on one and six CPUs with GICv3 and four CPUs with GICv2. The scheduler and ordinary sleeper timer keep their existing bounds. Battery impact is unmeasured.

### Review note for 118

With DAIF masked, a level-triggered wake source can end WFI without kernel acknowledgement. The guest test claims two high SPIs, leaves the first pending, wakes on the second and completes each exactly once. On QEMU GICv3 the host also reads both priorities back. One wait replaced 30 for a 600 ms wake. ACPI and device-tree trials pass with both GIC versions. Physical GPIO0 wake remains unverified.

### Review note for 119

Please review snapshot lifetime on the source addrspace handle and the EAGAIN case after last close. Six-core AArch64 QEMU reproduced duplicate executable pages during USB enumeration. The deterministic 48-mapping probe failed on the old kernel and passed with this change.
