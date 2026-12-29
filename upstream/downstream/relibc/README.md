# relibc downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `ab341ba4b18c0836ae41d56fe4b4697725901b15`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-aarch64-fix-sigentry-x1-x2-order-and-static-tlsdesc-offset-reentra.patch) | aarch64: fix sigentry x1/x2 order and static TLSDESC offset; reentrant thread dtors | f17b42ba3 |
| [2](002-ld-so-lay-out-static-tls-upwards-on-aarch64-tls-variant-i.patch) | ld.so: lay out static TLS upwards on aarch64 (TLS variant I) | 53d36267c |
| [3](003-pthread-make-condattr-rwlockattr-setters-actually-store-the-value.patch) | pthread: make condattr/rwlockattr setters actually store the value | ea6fd0784 |
| [4](004-futex-don-t-panic-when-a-wake-fails.patch) | futex: don't panic when a wake fails | 5847fdc22 |
| [5](005-socket-report-0-0-0-0-0-for-an-unbound-socket-instead-of-panicking.patch) | socket: report 0.0.0.0:0 for an unbound socket instead of panicking | 5aedf0a62 |
| [6](006-getrusage-report-cpu-time-from-the-kernel-s-cpu-time-clocks.patch) | getrusage: report CPU time from the kernel's CPU-time clocks | cf8f12fcf |
| [7](007-setsockopt-accept-tcp-nagle-and-keepalive-options-quietly.patch) | setsockopt: accept TCP Nagle and keepalive options quietly | 918f5093a |
| [8](008-redox-rename-link-into-the-root-directory.patch) | redox: rename/link into the root directory | 568d909d0 |
| [9](009-ioctl-forward-drm-driver-ioctls-and-sync-objects-as-raw-structs.patch) | ioctl: forward DRM driver ioctls and sync objects as raw structs | 1d58a65ea |
| [10](010-dlclose-run-the-library-s-exit-handlers-before-unmapping-it.patch) | dlclose: run the library's exit handlers before unmapping it | b7b86b340 |
| [11](011-connect-a-blocking-tcp-connect-waits-for-the-handshake.patch) | connect: a blocking TCP connect waits for the handshake | 4e072841e |
| [12](012-sysconf-accept-the-pre-unification-redox-constant-values.patch) | sysconf: accept the pre-unification Redox constant values | 85398a298 |
| [13](013-scanf-accept-a-sign-before-numbers.patch) | scanf: accept a sign before numbers | 5f109ed67 |
| [14](014-termios-implement-cfget-cfset-speed-on-redox.patch) | termios: implement cfget/cfset*speed on Redox | 1d442e5b7 |
| [15](015-time-implement-wcsftime-c-g-g-and-fix-iso-week-numbers.patch) | time: implement wcsftime, %c/%G/%g, and fix ISO week numbers | 7937f622b |
| [16](016-sys-times-implement-times.patch) | sys/times: implement times() | 76e1bda04, df2a43f0b, db4c818e0 |
| [17](017-sched-stdlib-implement-sched-parameters-and-secure-getenv.patch) | sched, stdlib: implement sched_* parameters and secure_getenv | 4dcee16fe |
| [18](018-stdlib-h-include-alloca-h.patch) | stdlib.h: include <alloca.h> | a11bfd56d |
| [19](019-time-implement-clock-settime-clock-realtime-and-settimeofday-on-re.patch) | time: implement clock_settime(CLOCK_REALTIME) and settimeofday on Redox | 968899f9f |
| [20](020-redox-rt-save-the-fp-simd-state-across-signal-handlers-on-aarch64.patch) | redox-rt: save the FP/SIMD state across signal handlers on aarch64 | 41b68c405, 3624f877b, f7ff7657d |
| [21](021-redox-rt-cpu-exceptions-as-signals-on-aarch64.patch) | redox-rt: CPU exceptions as signals on aarch64 | df8fb0a29, 47337a7bd, bcc6d4091 |
| [22](022-setjmp-aarch64-sigsetjmp-mask-clobbered-the-saved-x28.patch) | setjmp: aarch64 sigsetjmp mask clobbered the saved x28 | 4f2805032 |
| [23](023-redox-rt-aarch64-signal-entry-thread-directed-signals.patch) | redox-rt: aarch64 signal entry: thread-directed signals | 5e3814129 |
| [24](024-redox-rt-crash-dumps-on-aarch64.patch) | redox-rt: crash dumps on aarch64 | ff454c70d |
| [25](025-redox-rt-crash-dumps-for-abort-and-friends-on-aarch64-too.patch) | redox-rt: crash dumps for abort and friends on aarch64 too | 8cf59d5d6 |
| [26](026-run-the-program-s-init-fini-arrays-once-with-lld-linked-programs.patch) | Run the program's init/fini arrays once with lld-linked programs | 006989786 |
| [27](027-redox-rt-load-an-interpreter-less-pie-image-high.patch) | redox-rt: load an interpreter-less PIE image high | 0cc3c4100 |
| [28](028-redox-rt-raise-the-mmap-minimum-for-a-high-placed-pie-image.patch) | redox-rt: raise the mmap minimum for a high-placed PIE image | c572931ac |
| [29](029-ld-so-print-the-manual-mode-argv-env-auxv-dump-only-with-ld-debug.patch) | ld.so: print the manual-mode argv/env/auxv dump only with LD_DEBUG | 64de300dc |
| [30](030-ld-so-print-the-manual-mode-entry-address-only-with-ld-debug.patch) | ld.so: print the manual-mode entry address only with LD_DEBUG | e6e39327e |
| [31](031-aarch64-use-the-alternate-signal-stack-and-report-it-in-uc-stack.patch) | aarch64: use the alternate signal stack and report it in uc_stack | 9f133ff54 |
| [32](032-access-faccessat-eacces-and-root-may-read-and-write-anything.patch) | access/faccessat: EACCES, and root may read and write anything | 9be7cffe9 |
| [33](033-login-tty-pass-tiocsctty-its-argument-by-value.patch) | login_tty: pass TIOCSCTTY its argument by value | c92a3c427 |
| [34](034-tests-longest-expected-file-match-first-fix-evaluation-order-tests.patch) | tests: longest expected-file match first; fix evaluation-order tests | 4dba57080 |
| [35](035-aarch64-pass-the-sigaltstack-offsets-to-the-signal-trampoline-asm.patch) | aarch64: pass the sigaltstack offsets to the signal trampoline asm | 0535705ed |
| [36](036-pthread-exit-on-the-main-thread-keep-the-main-stack-mapped.patch) | pthread_exit on the main thread: keep the main stack mapped | f328b107f |
| [37](037-poll-match-events-to-pollfds-by-fd-too-count-pollfds-not-events.patch) | poll: match events to pollfds by fd too, count pollfds not events | e2f05947c |
| [38](038-exec-pass-the-program-path-to-ld-so-as-at-execfn.patch) | exec: pass the program path to ld.so as AT_EXECFN | 949216084 |
| [39](039-execve-name-a-script-s-interpreter-as-the-program-executed.patch) | execve: name a script's interpreter as the program executed | 08d332dfe |
| [40](040-sysconf-sc-arg-max-is-256-kib-not-4096.patch) | sysconf: _SC_ARG_MAX is 256 KiB, not 4096 | 96323b812 |
| [41](041-utimensat-honour-at-symlink-nofollow-via-the-platform-implementati.patch) | utimensat: honour AT_SYMLINK_NOFOLLOW (via the platform implementation) | 4365742a1 |
| [42](042-unistd-sethostname-host-name-is-the-first-line-of-etc-hostname.patch) | unistd: sethostname; host name is the first line of /etc/hostname | 083ad26d1 |
| [43](043-redox-write-raises-sigpipe-on-epipe.patch) | redox: write() raises SIGPIPE on EPIPE | db4add650 |
| [44](044-start-keep-inherited-signal-state-in-dynamic-programs.patch) | start: keep inherited signal state in dynamic programs | aa9119114 |
| [45](045-unistd-ttyname-r-only-names-terminals.patch) | unistd: ttyname_r only names terminals | b14f10296 |
| [46](046-libc-scheme-scheme-libc-fd-n-for-dev-fd.patch) | libc scheme: /scheme/libc/fd/N (for /dev/fd) | 283d2edbb |
| [47](047-redox-mknod-and-mkfifo-fail-for-node-types-there-are-none-of.patch) | redox: mknod and mkfifo fail for node types there are none of | 4f24b5411 |
| [48](048-stdlib-getloadavg.patch) | stdlib: getloadavg | f062f7167 |
| [49](049-mknod-make-fifos-s-ififo-on-file-systems-that-store-them.patch) | mknod: make FIFOs (S_IFIFO) on file systems that store them | 7686ec842 |
| [50](050-aarch64-signals-return-through-sys-sigreturn-keeping-x18.patch) | aarch64 signals: return through SYS_SIGRETURN, keeping x18 | 7bff08e4f |
| [51](051-redox-setitimer-getitimer-itimer-real-posix-timer-fixes.patch) | redox: setitimer/getitimer(ITIMER_REAL); POSIX timer fixes | ba9a3387f |
| [52](052-timespec-subtract-borrow-gave-tv-nsec-above-one-second.patch) | timespec::subtract: borrow gave tv_nsec above one second | c8e184293 |
| [53](053-sysconf-sc-iov-max-iov-max-1024.patch) | sysconf: _SC_IOV_MAX (IOV_MAX, 1024) | 381961ca2 |
| [54](054-timer-gettime-report-the-next-period-of-a-periodic-timer-that-is-p.patch) | timer_gettime: report the next period of a periodic timer that is past due | 2059969c7 |
| [55](055-msync-check-the-arguments-and-succeed-instead-of-enosys.patch) | msync: check the arguments and succeed instead of ENOSYS | 61f4798e0 |
| [56](056-redox-file-locks-flock-f-setlkw-f-ofd-setlkw-seek-cur-seek-end-ran.patch) | Redox file locks: flock(), F_SETLKW/F_OFD_SETLKW, SEEK_CUR/SEEK_END ranges | 3426dd1c9 |
| [57](057-globbing-in-scheme-non-zero-d-ino-and-in-relative-opens.patch) | Globbing in /scheme: non-zero d_ino, and . / .. in relative opens | 719f6e8f8 |
| [58](058-openat-also-resolve-paths-via-the-cwd-after-eacces.patch) | openat: also resolve ./.. paths via the cwd after EACCES | 3d18532ec |
| [59](059-exec-map-program-segments-from-the-file-instead-of-copying-them.patch) | exec: map program segments from the file instead of copying them | 7ab3547a1 |
| [60](060-syslog-deliver-each-message-without-nul-bytes-as-ident-pid.patch) | syslog: deliver each message, without NUL bytes, as ident[pid] | 5a2a63eb7 |
| [61](061-sockets-ip-ttl-through-netstack-s-hop-limit-setting.patch) | sockets: IP_TTL through netstack's hop_limit setting | 3d9cfd16b |
| [62](062-syslog-messages-with-a-facility-were-dropped-openlog-s-facility.patch) | syslog: messages with a facility were dropped; openlog's facility | 9f134dd8e |
| [63](063-utmpx-h-login-records.patch) | utmpx.h: login records | 92f826e50 |
| [64](064-res-init.patch) | res_init | 0d9cff0f5 |
| [65](065-ioctl-tiocsctty-make-the-caller-s-process-group-the-terminal-s-for.patch) | ioctl TIOCSCTTY: make the caller's process group the terminal's foreground group | 49212437a |
| [66](066-setgroups-succeed-for-root-instead-of-enosys.patch) | setgroups: succeed for root instead of ENOSYS | 42f424a4c |
| [67](067-utmpx-h-define-ut-addr-as-ut-addr-v6-0-as-glibc-does.patch) | utmpx.h: define ut_addr as ut_addr_v6[0], as glibc does | 0bdf76b46 |
| [68](068-poll-a-forked-child-opens-its-own-event-queue.patch) | poll: a forked child opens its own event queue | 0fb70c78c |
| [69](069-poll-one-registration-per-fd-drop-events-of-earlier-calls.patch) | poll: one registration per fd; drop events of earlier calls | c5818111b |
| [70](070-madvise-accept-advisory-hints-without-a-todo-log.patch) | madvise: accept advisory hints without a TODO log | d6d7a1864 |
| [71](071-build-libc-with-unwind-tables.patch) | Build libc with unwind tables | e1711ba73 |
| [72](072-ld-so-r-debug-is-a-plain-struct-r-debug-at-its-symbol.patch) | ld.so: _r_debug is a plain struct r_debug at its symbol | 140edc976 |
| [73](073-setjmp-h-declare-setjmp-and-longjmp-siglongjmp-returns-void.patch) | setjmp.h: declare _setjmp and _longjmp; siglongjmp returns void | f26e4c8ab |
| [74](074-redox-rt-exec-copy-argument-and-environment-strings-in-one-mapping.patch) | redox-rt exec: copy argument and environment strings in one mapping | 5541dd430 |
| [75](075-pthread-close-each-thread-s-handles-when-it-ends.patch) | pthread: close each thread's handles when it ends | 9439a7c0e |
| [76](076-pthread-free-a-thread-detached-after-it-has-exited.patch) | pthread: free a thread detached after it has exited | 876123b77 |
| [77](077-pthread-unmap-a-finished-thread-s-whole-tls-region.patch) | pthread: unmap a finished thread's whole TLS region | 5fc328d82 |
| [78](078-ld-so-prelink-libc-so-s-relative-relocations-for-the-address-exec.patch) | ld.so: prelink libc.so's relative relocations for the address exec loads it at | 13aafc26f |
| [79](079-printf-g-keeps-p-significant-digits-for-values-below-1.patch) | printf: %g keeps P significant digits for values below 1 | b2ccc0efe |
| [80](080-printf-e-rounds-the-mantissa-exactly-and-carries-into-the-exponent.patch) | printf: %e rounds the mantissa exactly and carries into the exponent | 583e8e355 |
| [81](081-redox-rt-sigwait-could-sleep-through-a-signal-sent-as-it-started.patch) | redox-rt: sigwait could sleep through a signal sent as it started | c03375e7b |
| [82](082-redox-rt-a-new-thread-does-not-allow-every-signal-while-it-starts.patch) | redox-rt: a new thread does not allow every signal while it starts | a8236ea32 |
| [83](083-redox-rt-block-a-new-thread-s-signals-before-procmgr-learns-of-it.patch) | redox-rt: block a new thread's signals before procmgr learns of it | b13e98c88 |
| [84](084-redox-rt-sigwait-and-sigsuspend-scrambled-the-signal-mask-on-retur.patch) | redox-rt: sigwait and sigsuspend scrambled the signal mask on return | d24a1b0c4 |
| [85](085-posix-spawn-handle-posix-spawn-setscheduler-instead-of-todo.patch) | posix_spawn: handle POSIX_SPAWN_SETSCHEDULER instead of todo!() | 05dfe4e11 |
| [86](086-semaphore-retry-the-futex-wait-on-eagain.patch) | semaphore: retry the futex wait on EAGAIN | 45457a3d7 |
| [87](087-epoll-level-triggered-registrations-by-default.patch) | epoll: level-triggered registrations by default | 5e2afe930 |
| [88](088-epoll-re-check-level-triggered-files-before-the-next-wait.patch) | epoll: re-check level-triggered files before the next wait | de00be065 |
| [89](089-ioctl-tiocpkt-on-redox-posix-openpt-opens-masters-without-packet-m.patch) | ioctl: TIOCPKT on Redox; posix_openpt opens masters without packet mode | 74819ac13 |
| [90](090-dup2-ebadf-for-negative-fds-instead-of-a-redox-rt-panic.patch) | dup2: EBADF for negative fds instead of a redox-rt panic | 63a185599 |
| [91](091-connect-einprogress-for-a-non-blocking-tcp-connect-still-in-progre.patch) | connect: EINPROGRESS for a non-blocking TCP connect still in progress | c1077bfd7 |
| [92](092-signal-nsig-is-sigrtmax-1-65-as-on-linux.patch) | signal: NSIG is SIGRTMAX + 1 (65), as on Linux | 9b24404f6 |
| [93](093-semaphore-named-semaphores-sem-open-sem-close-sem-unlink.patch) | semaphore: named semaphores (sem_open, sem_close, sem_unlink) | 67b6bdaf4 |
| [94](094-abort-terminate-with-sigabrt.patch) | abort: terminate with SIGABRT | 3a3e455cf |
| [95](095-posix-spawn-single-bit-flags-child-pid-for-setpgid-setpriority-set.patch) | posix_spawn: single-bit flags, child pid for setpgid/setpriority, SETSIGDEF | 3de1cf7d1 |
| [96](096-open-take-the-flock-lock-for-o-exlock-and-o-shlock.patch) | open: take the flock() lock for O_EXLOCK and O_SHLOCK | 6b4f8f9f5 |
| [97](097-connect-einprogress-for-every-non-blocking-tcp-connect-real-so-err.patch) | connect: EINPROGRESS for every non-blocking TCP connect; real SO_ERROR | 9a983ef8b |
| [98](098-posix-spawn-honour-posix-spawn-setsid.patch) | posix_spawn: honour POSIX_SPAWN_SETSID | 9a48e4de1 |
| [99](099-ioctl-enotty-for-terminal-calls-on-files-that-are-not-terminals.patch) | ioctl: ENOTTY for terminal calls on files that are not terminals | 2b6305dc0 |
| [100](100-setenv-unsetenv-einval-for-an-empty-name-or-one-with-fpathconf-pat.patch) | setenv/unsetenv: EINVAL for an empty name or one with '='; fpathconf/pathconf check the file | 85049782b |
| [101](101-clock-getres-clock-process-cputime-id-and-clock-thread-cputime-id.patch) | clock_getres: CLOCK_PROCESS_CPUTIME_ID and CLOCK_THREAD_CPUTIME_ID | 3af863133 |
| [102](102-open-stat-a-path-that-ends-with-must-name-a-directory.patch) | open/stat: a path that ends with '/' must name a directory | a9a176bac |
| [103](103-getsockopt-so-protocol.patch) | getsockopt: SO_PROTOCOL | b665572bb |
| [104](104-getaddrinfo-numeric-addresses-and-etc-hosts-before-dns.patch) | getaddrinfo: numeric addresses and /etc/hosts before DNS | 86098df9a |
| [105](105-epoll-forget-level-triggered-registrations-of-a-closed-fd.patch) | epoll: forget level-triggered registrations of a closed fd | 308f3d1e7 |
| [106](106-epoll-ctl-eexist-enoent-and-einval-as-on-linux.patch) | epoll_ctl: EEXIST, ENOENT and EINVAL as on Linux | 830b2f73c |
| [107](107-net-if-h-the-real-interfaces-names-written-to-the-caller-s-buffer.patch) | net/if.h: the real interfaces, names written to the caller's buffer | c65c6a304 |
| [108](108-select-ebadf-for-an-fd-that-has-the-number-of-select-s-epoll-file.patch) | select: EBADF for an fd that has the number of select's epoll file | e2e793e3b |
| [109](109-socket-sendmsg-on-netstack-sockets-listen-checks-socketpair-flags.patch) | socket: sendmsg on netstack sockets, listen checks, socketpair flags | 6ca60a58a |
| [110](110-getifaddrs-the-interfaces-and-their-ipv4-addresses.patch) | getifaddrs: the interfaces and their IPv4 addresses | 40b557d70 |
| [111](111-sendto-sendmsg-af-unix-destination-addresses.patch) | sendto/sendmsg: AF_UNIX destination addresses | b5118b06c |
| [112](112-getsockname-getpeername-an-unbound-unix-socket-is-unnamed.patch) | getsockname/getpeername: an unbound Unix socket is unnamed | ad94f05fd |
| [113](113-pthread-atfork-prepare-handlers-run-in-reverse-registration-order.patch) | pthread_atfork: prepare handlers run in reverse registration order | b5dc49342 |
| [114](114-epoll-hold-the-level-trigger-table-across-fork.patch) | epoll: hold the level-trigger table across fork | a465d3459 |
| [115](115-time-implement-clock-nanosleep.patch) | time: implement clock_nanosleep | b46999f20 |
| [116](116-strftime-flags-and-field-widths-c-is-the-century.patch) | strftime: flags and field widths; %C is the century | fdd3b1e75 |
| [117](117-redox-rt-take-the-file-table-locks-in-one-order-in-fdcntl.patch) | redox-rt: take the file-table locks in one order in fdcntl | a07547e1b |
| [118](118-poll-wait-only-for-what-is-left-of-the-timeout-in-each-round.patch) | poll: wait only for what is left of the timeout in each round | 923a678aa |
| [119](119-wcsxfrm-copies-c-collation-c-paths-are-relative-unless-scheme-c-ex.patch) | wcsxfrm copies (C collation); 'C:' paths are relative unless scheme C exists | 5a85e969b |
| [120](120-select-leave-the-fd-sets-alone-unless-the-wait-succeeds.patch) | select: leave the fd sets alone unless the wait succeeds | e687194dd |
| [121](121-select-hangup-and-error-make-an-fd-readable-error-makes-it-writabl.patch) | select: hangup and error make an fd readable, error makes it writable | 6b290aefe |
| [122](122-redox-rt-aarch64-keep-the-interrupted-code-s-flags-with-sa-onstack.patch) | redox-rt aarch64: keep the interrupted code's flags with SA_ONSTACK | e6362c428 |
| [123](123-socket-tcp-nodelay-listen-on-an-unbound-socket-getaddrinfo-service.patch) | socket: TCP_NODELAY, listen on an unbound socket, getaddrinfo service names | 780b3202f |
| [124](124-socket-keep-fd-cloexec-across-bind-and-connect.patch) | socket: keep FD_CLOEXEC across bind and connect | d6f47eb91 |
| [125](125-redox-rt-re-enable-signal-delivery-in-a-forked-child.patch) | redox-rt: re-enable signal delivery in a forked child | c91cc573a |
| [126](126-time-implement-clock-getcpuclockid-pthread-getcpuclockid-for-the-c.patch) | time: implement clock_getcpuclockid; pthread_getcpuclockid for the calling thread | 5eb0fb334, 09f0709ea |
| [127](127-socket-bind-an-unbound-udp-socket-on-sendto-keep-epoll-watching-it.patch) | socket: bind an unbound UDP socket on sendto; keep epoll watching it | 9518912c6 |
| [128](128-socket-af-unix-bind-to-an-existing-path-fails-with-eaddrinuse.patch) | socket: AF_UNIX bind to an existing path fails with EADDRINUSE | f5e408361, 270fd0ff2 |
| [129](129-redox-close-the-sched-affinity-handle-after-use.patch) | redox: close the sched-affinity handle after use | 40372fdc1 |
| [130](130-redox-close-the-sched-affinity-handle-with-redox-rt.patch) | redox: close the sched-affinity handle with redox_rt | 0c2c4631b |
| [131](131-redox-itimer-virtual-and-itimer-prof-and-process-cpu-time-posix-ti.patch) | redox: ITIMER_VIRTUAL and ITIMER_PROF, and process CPU-time POSIX timers | a5c712018, ef1b94de6 |
| [132](132-redox-rt-keep-signals-blocked-until-a-new-program-applies-its-inhe.patch) | redox-rt: keep signals blocked until a new program applies its inherited mask | 611071328 |
| [133](133-redox-mkdir-of-a-path-with-a-trailing-slash-makes-the-directory.patch) | redox: mkdir of a path with a trailing slash makes the directory | ef7a87ea7 |
| [134](134-uid-t-and-gid-t-are-unsigned.patch) | uid_t and gid_t are unsigned | 25c496f18 |
| [135](135-redox-rt-keep-the-st-dev-a-scheme-reports-in-fstat.patch) | redox-rt: keep the st_dev a scheme reports in fstat | 3bd09f133 |
| [136](136-pthread-getcpuclockid-gives-every-thread-its-own-cpu-time-clock.patch) | pthread_getcpuclockid gives every thread its own CPU-time clock | 04d36032d |
| [137](137-ld-so-accept-arguments-that-are-not-utf-8.patch) | ld.so: accept arguments that are not UTF-8 | c0771fe42 |
| [138](138-setlocale-takes-the-locale-from-the-environment.patch) | setlocale("") takes the locale from the environment | f58e6aea2 |
| [139](139-socket-tcp-sockets-listen-at-listen-not-at-bind.patch) | socket: TCP sockets listen at listen(), not at bind() | 9a8a2a4a9 |
| [140](140-getaddrinfo-numeric-ipv6-addresses-af-inet6-gets-no-ipv4-results.patch) | getaddrinfo: numeric IPv6 addresses; AF_INET6 gets no IPv4 results | ef8654466 |
| [141](141-strftime-y-is-00-99-for-years-before-1900-too.patch) | strftime: %y is 00-99 for years before 1900 too | 2ab33c5b7 |
| [142](142-printf-integer-precision-excludes-the-sign-float-space-flags-a.patch) | printf: integer precision excludes the sign; float +/space flags; %a | 5afbf7a14 |
| [143](143-printf-overrides-0-aarch64-long-double-from-the-stack.patch) | printf: '-' overrides '0'; aarch64 long double from the stack | 90f8de29e |
| [144](144-redox-rt-8-mib-main-thread-stack.patch) | redox-rt: 8 MiB main-thread stack | 3c784f259 |
| [145](145-strftime-a-bare-is-the-date-1-conversion-again.patch) | strftime: a bare %+ is the date(1) conversion again | a94c21c73 |
| [146](146-socket-connect-on-udp-asks-netstack-to-bind-the-route-s-source.patch) | socket: connect() on UDP asks netstack to bind the route's source | 53b3ff836 |
| [147](147-tests-net-if-checks-the-real-interface-list.patch) | tests: net/if checks the real interface list | d50d36304 |
| [148](148-unistd-limits-the-remaining-sysconf-names-and-option-macros.patch) | unistd, limits: the remaining sysconf names and option macros | 3c67c9149 |
| [149](149-unistd-dup3-gethostid-seek-data-and-seek-hole.patch) | unistd: dup3, gethostid, SEEK_DATA and SEEK_HOLE | ef5b8eaf5 |
| [150](150-headers-fill-posix-gaps-os-test-s-include-suite-found.patch) | headers: fill POSIX gaps os-test's include suite found | aa0302959, a3e3a2ded |
| [151](151-stdio-fmemopen-and-open-memstream.patch) | stdio: fmemopen and open_memstream | 7f43d3a4b |
| [152](152-stdio-write-only-fmemopen-streams-keep-room-for-the-null-byte.patch) | stdio: write-only fmemopen streams keep room for the null byte | dbdb59686 |
| [153](153-fnmatch-rewrite-as-a-direct-matcher.patch) | fnmatch: rewrite as a direct matcher | a0ad421b3 |
| [154](154-printf-hhd-swprintf-wcwidth-mbsinit-and-c11-threads-fixes.patch) | printf %hhd, swprintf, wcwidth, mbsinit and C11 threads fixes | cf4d57959 |
| [155](155-posix-spawn-close-the-child-s-close-on-exec-descriptors.patch) | posix_spawn: close the child's close-on-exec descriptors | 338b93005 |
| [156](156-pthread-working-cancellation.patch) | pthread: working cancellation | 345d6dc0b |
| [157](157-pthread-bring-palsignal-into-scope-for-the-cancel-handler.patch) | pthread: bring PalSignal into scope for the cancel handler | 7ebfa98ef |
| [158](158-fexecve-give-ld-so-the-program-s-path-not-argv-0.patch) | fexecve: give ld.so the program's path, not argv[0] | 1913aa720 |
| [159](159-start-begin-programs-in-the-default-floating-point-environment.patch) | start: begin programs in the default floating-point environment | ecce00b75 |
| [160](160-pthread-report-the-scheduling-every-thread-actually-gets.patch) | pthread: report the scheduling every thread actually gets | 9e853a89a |
| [161](161-fenv-h-stop-undefining-complex-and-i.patch) | fenv.h: stop undefining complex and I | 739fd69b2 |
| [162](162-sys-wait-waitid.patch) | sys/wait: waitid | b139929e6 |
| [163](163-stdio-getline-and-fgets-honour-ungetc-getline-kept-stream-flags.patch) | stdio: getline and fgets honour ungetc; getline kept stream flags | 4907c7d2a |
| [164](164-posix-gaps-timer-getoverrun-pthread-mutex-clocklock-sig2str.patch) | POSIX gaps: timer_getoverrun, pthread_mutex_clocklock, sig2str... | 7e022b0c3 |
| [165](165-sys-socket-sockatmark-s-constants-by-path.patch) | sys_socket: sockatmark's constants by path | f9c9d4460 |
| [166](166-search-h-hsearch-tsearch-lsearch-insque-families.patch) | search.h: hsearch, tsearch, lsearch, insque families | 5cc21ec3d |
| [167](167-search-h-declare-its-types-as-posix-names-them.patch) | search.h: declare its types as POSIX names them | c7c46a155 |
| [168](168-stdio-scanf-without-seeking-wide-streams-kept-wide.patch) | stdio: scanf without seeking; wide streams kept wide | 4514b3535 |
| [169](169-wchar-drop-an-unused-import.patch) | wchar: drop an unused import | 1300bb662 |
| [170](170-strtold-wcstold-correctly-rounded-to-long-double.patch) | strtold, wcstold: correctly rounded to long double | e15d5d4c0, 2712aae7b |
| [171](171-getlogin-the-session-s-login-name.patch) | getlogin: the session's login name | b2b142c75 |
| [172](172-pthread-robust-mutexes-quiet-priority-ceilings.patch) | pthread: robust mutexes; quiet priority ceilings | 5e0dc563a |
| [173](173-errno-ewouldblock-is-eagain.patch) | errno: EWOULDBLOCK is EAGAIN | d4d98e657 |
| [174](174-crypt-traditional-des-for-two-character-salts.patch) | crypt: traditional DES for two-character salts | b1d26d0a4 |
| [175](175-socket-listen-on-af-unix-stream-sockets-umask-for-the-socket-file.patch) | socket: listen() on AF_UNIX stream sockets; umask for the socket file | 272e4451b |
| [176](176-o-clofork-fd-clofork-and-f-dupfd-clofork.patch) | O_CLOFORK, FD_CLOFORK and F_DUPFD_CLOFORK | bde26dba6 |
| [177](177-printf-eoverflow-past-int-max-asprintf-enomem.patch) | printf: EOVERFLOW past INT_MAX; asprintf ENOMEM | c9db8ab84 |
| [178](178-ioctl-controlling-terminals-belong-to-sessions-tiocsctty-tiocnotty.patch) | ioctl: controlling terminals belong to sessions (TIOCSCTTY, TIOCNOTTY) | fd0bdbf6b |
| [179](179-socket-bind-and-connect-keep-fd-clofork.patch) | socket: bind and connect keep FD_CLOFORK | 81ea63a7e |
| [180](180-redox-rt-ppoll-pselect-deliver-signals-their-mask-unblocks.patch) | redox-rt: ppoll/pselect deliver signals their mask unblocks | 08612e631 |
| [181](181-regex-src-header-regex-engine-rs.patch) | regex / src/header/regex/engine.rs | 5137849da |
| [182](182-regex-new-posix-regex-engine-in-place-of-posix-regex.patch) | regex: new POSIX regex engine in place of posix-regex | 5137849da |
| [183](183-regex-leave-a-failed-regex-t-safe-to-regfree.patch) | regex: leave a failed regex_t safe to regfree() | d766c0015 |
| [184](184-signal-sigstksz-is-16-kib.patch) | signal: SIGSTKSZ is 16 KiB | b0ad1ebcb |
| [185](185-posix-spawnp-search-path-from-the-child-s-working-directory.patch) | posix_spawnp: search PATH from the child's working directory | f9bcc49ed |
| [186](186-abort-no-log-line.patch) | abort: no log line | f2feca0ff |
| [187](187-stdio-wide-scanf-reads-from-files.patch) | stdio: wide scanf reads from files | f06b99eec |
| [188](188-redox-rt-getpriority-setpriority-for-process-groups-and-users.patch) | redox-rt: getpriority/setpriority for process groups and users | 825c3ee9c |
| [189](189-exec-less-stack-for-execvp-and-execve.patch) | exec: less stack for execvp and execve | 7f9a0e76d |
| [190](190-openat-fallbacks-in-functions-of-their-own.patch) | openat: fallbacks in functions of their own | 0aa4073fe |
| [191](191-sys-shm-h-system-v-shared-memory-through-ipcd.patch) | sys/shm.h: System V shared memory through ipcd | cd14465e6 |
| [192](192-sys-shm-h-mode-t-is-signed.patch) | sys/shm.h: mode_t is signed | bceb50490 |
| [193](193-uchar-h-mbrtoc16-c16rtomb-mbrtoc32-c32rtomb.patch) | uchar.h: mbrtoc16, c16rtomb, mbrtoc32, c32rtomb | 65fe372f7 |
| [194](194-setkey-encrypt-des-with-the-crypt-core.patch) | setkey, encrypt: DES with the crypt core | 36bf0552e |
| [195](195-wchar-h-open-wmemstream.patch) | wchar.h: open_wmemstream | bd800540f |
| [196](196-iconv-h-iconv-open-iconv-iconv-close.patch) | iconv.h: iconv_open, iconv, iconv_close | 650ee09fb |
| [197](197-iconv-bind-the-utf-16-order-in-its-own-arm.patch) | iconv: bind the UTF-16 order in its own arm | fbdf59632 |
| [198](198-iconv-byte-orders-and-marks-as-glibc.patch) | iconv: byte orders and marks as glibc | 6f18e3b29 |
| [199](199-libintl-h-gettext-with-mo-catalogs.patch) | libintl.h: gettext with .mo catalogs | 820b4e000 |
| [200](200-libintl-language-replaces-the-locale-s-language.patch) | libintl: $LANGUAGE replaces the locale's language | 6af90ec5d |
| [201](201-setlocale-lc-all-names-every-category-composite-names.patch) | setlocale: LC_ALL names every category; composite names | 239ab4170 |
| [202](202-setlocale-accept-again-the-environment-s-names-without-data.patch) | setlocale: accept again the environment's names without data | 0d97c60fa |
| [203](203-ftw-h-ftw-and-nftw.patch) | ftw.h: ftw and nftw | ecb273db6 |
| [204](204-ftw-callback-types-written-out-for-cbindgen.patch) | ftw: callback types written out for cbindgen | 69cc69c83 |
| [205](205-ftw-no-directory-walked-twice-ftw-s-dangling-links-trailing-slashe.patch) | ftw: no directory walked twice; ftw's dangling links; trailing slashes | 184fc2072, b1381fa6d |
| [206](206-nl-types-h-catopen-catgets-catclose.patch) | nl_types.h: catopen, catgets, catclose | ad34e47c4 |
| [207](207-nl-types-h-under-its-name-was-nl-types-h.patch) | nl_types.h under its name (was nl/types.h) | f366ad802 |
| [208](208-wordexp-h-wordexp-and-wordfree.patch) | wordexp.h: wordexp and wordfree | a9bdb0e96 |
| [209](209-strfmon-from-the-locale-strfmon-l.patch) | strfmon from the locale; strfmon_l | 3a90ecbe3 |
| [210](210-locale-sources-whole-values-and-uxxxx-characters.patch) | locale sources: whole values and <Uxxxx> characters | 050f7eda2 |
| [211](211-strfmon-va-list-parameters-need-not-be-mut.patch) | strfmon: va_list parameters need not be mut | e11cc3b79 |
| [212](212-ndbm-h-dbm-open-and-the-rest.patch) | ndbm.h: dbm_open and the rest | a515fba77 |
| [213](213-getdate-and-getlocalename-l.patch) | getdate and getlocalename_l | 7c51ae580 |
| [214](214-getdate-the-template-file-s-status-first-3-when-it-is-missing.patch) | getdate: the template file's status first (3 when it is missing) | f6f536cf7 |
| [215](215-devctl-h-posix-devctl-over-ioctl.patch) | devctl.h: posix_devctl over ioctl | b2afb95ba |
| [216](216-aio-h-asynchronous-i-o-on-threads.patch) | aio.h: asynchronous I/O on threads | 090d88438 |
| [217](217-aio-sigset-t-from-its-own-module.patch) | aio: sigset_t from its own module | 074ae3e95 |
| [218](218-aio-h-struct-sigevent-and-struct-timespec.patch) | aio.h: struct sigevent and struct timespec | b5b1fe394 |
| [219](219-aio-read-and-write-descriptors-without-an-offset.patch) | aio: read and write descriptors without an offset | 5c2f9b266 |
| [220](220-exec-no-double-close-on-failure-fexecve-keeps-its-descriptor-eacce.patch) | exec: no double close on failure; fexecve keeps its descriptor; EACCES | 9d52cd1d5 |
| [221](221-fexecve-really-leave-the-caller-s-descriptor-open.patch) | fexecve: really leave the caller's descriptor open | a829fce05 |
| [222](222-sys-msg-h-and-sys-sem-h-system-v-message-queues-and-semaphores.patch) | sys/msg.h and sys/sem.h: System V message queues and semaphores | f80436453 |
| [223](223-sys-sem-h-export-struct-semid-ds-only-semctl-s-variadic-argument-u.patch) | sys/sem.h: export struct semid_ds (only semctl's variadic argument uses it) | d61824cdf |
| [224](224-mqueue-h-posix-message-queues.patch) | mqueue.h: POSIX message queues | e91497e53 |
| [225](225-redox-rt-sigcont-s-default-action-restarts-what-it-interrupted.patch) | redox-rt: SIGCONT's default action restarts what it interrupted | fa8846c5f |
| [226](226-redox-rt-sigqueue-of-a-standard-signal-keeps-si-code-and-si-value.patch) | redox-rt: sigqueue of a standard signal keeps si_code and si_value | d3ae06a0b |
| [227](227-redox-rt-the-signal-trampolines-sigdeq-call-passes-callflags-read.patch) | redox-rt: the signal trampolines' Sigdeq call passes CallFlags::READ | 2e5e5aecb |
| [228](228-getsockopt-so-error-report-the-error-netstack-holds-for-an-inet-so.patch) | getsockopt SO_ERROR: report the error netstack holds for an inet socket | 1aed2237a |
| [229](229-netdb-use-netstack-s-current-name-server-dhcp-s-then-etc-net-dns.patch) | netdb: use netstack's current name server (DHCP's), then /etc/net/dns | 7ef698a2c |
| [230](230-sys-auxv-h-getauxval-returns-the-auxiliary-vector-at-and-hwcap.patch) | sys/auxv.h: getauxval returns the auxiliary vector; AT_* and HWCAP_* | b4f00c5bf |
| [231](231-signal-name-the-registers-of-the-aarch64-mcontext.patch) | signal: name the registers of the aarch64 mcontext | eec47900f |
| [232](232-signal-c-uchar-is-only-used-by-the-x86-and-riscv64-mcontext.patch) | signal: c_uchar is only used by the x86 and riscv64 mcontext | 68c927d18, 283e2a872 |
| [233](233-getauxval-at-pagesz-from-exec-at-hwcap-from-the-kernel-ucontext-h.patch) | getauxval: AT_PAGESZ from exec, AT_HWCAP from the kernel; <ucontext.h> | a9f2d59a5, de3e7bda2 |
| [234](234-fork-hold-the-heap-and-fd-table-locks-while-the-address-space-is-c.patch) | fork: hold the heap and fd table locks while the address space is copied | 0d065d386 |
| [235](235-fork-release-the-copy-time-locks-in-the-child.patch) | fork: release the copy-time locks in the child | d0ef9e366 |
| [236](236-fork-release-the-copy-time-locks-first-in-child-hook.patch) | fork: release the copy-time locks first in child_hook | ef8b1247f |
| [237](237-ld-so-load-the-c-library-once-under-any-of-its-names.patch) | ld.so: load the C library once under any of its names | a4d15643f |
| [238](238-pthread-atfork-one-handler-list-for-the-process.patch) | pthread_atfork: one handler list for the process | 3262a38d8 |
| [239](239-fork-hold-the-epoll-table-and-working-directory-locks-in-fork-itse.patch) | fork: hold the epoll table and working directory locks in fork() itself | 2669a91fd |
| [240](240-fork-hold-the-process-info-and-sigaction-locks-while-copying-too.patch) | fork: hold the process info and sigaction locks while copying too | 4cf00d4a0, ee9cc8058 |
| [241](241-fork-release-the-standard-streams-locks-in-the-child.patch) | fork: release the standard streams' locks in the child | 706e1b4d9 |
| [242](242-fork-hold-the-time-zone-and-thread-table-locks-across-the-copy-too.patch) | fork: hold the time zone and thread table locks across the copy too | 9441e3c62, 34604bb90 |
| [243](243-redox-rt-aarch64-spurious-signal-entries-use-the-alternate-stack-a.patch) | redox-rt aarch64: spurious signal entries use the alternate stack and keep a tmp_disable_signals section closed | ebe73247e |
| [244](244-redox-rt-aarch64-fork-restores-d8-d15-and-the-rounding-mode-in-the.patch) | redox-rt aarch64: fork restores d8-d15 and the rounding mode in the child | 9c4716c6e |
| [245](245-tests-recvmsg-on-a-unix-stream-client-before-the-server-accepts.patch) | tests: recvmsg on a Unix stream client before the server accepts | 2a41e7551 |
| [246](246-ld-so-aarch64-dynamic-tls-descriptors-allocate-a-missing-dtv-entry.patch) | ld_so: aarch64 dynamic TLS descriptors allocate a missing DTV entry | 2549d14fd |
| [247](247-epoll-an-epoll-instance-inside-another-is-ready-while-its-files-ar.patch) | epoll: an epoll instance inside another is ready while its files are | d62a2b9bd |
| [248](248-ld-so-one-process-wide-list-of-tls-masters.patch) | ld_so: one process-wide list of TLS masters | b510dd780 |
| [249](249-dlfcn-dlsym-rtld-next.patch) | dlfcn: dlsym(RTLD_NEXT, ...) | ccd2b6829 |
| [250](250-ld-so-ld-preload.patch) | ld_so: LD_PRELOAD | a0c66bd40 |
| [251](251-limits-pthread-stack-min-is-16-kib.patch) | limits: PTHREAD_STACK_MIN is 16 KiB | 9a54d67ec |
| [252](252-unistd-getdtablesize-and-sysconf-sc-open-max-follow-rlimit-nofile.patch) | unistd: getdtablesize and sysconf(_SC_OPEN_MAX) follow RLIMIT_NOFILE | d779c0dfc |
| [253](253-posix-fallocate-no-lock.patch) | posix_fallocate: no lock | ae9781e0a |
| [254](254-fcntl-f-getlk-sends-the-request-range-and-reports-the-lock-s-start.patch) | fcntl: F_GETLK sends the request range and reports the lock's start | 49e53b55d |
| [255](255-static-phdrs.patch) | Return program headers for static executables (Codex) | 5be7699f0 |
| [256](256-initial-ids.patch) | Provide AT_SECURE and process IDs before running constructors (Codex) | 1c405921d |

### Review note for 255

GCC 13's new Redox unwinder looks up PT_GNU_EH_FRAME using
`dl_iterate_phdr`. The static path returned before calling the callback,
so `uw_init_context_1` aborted when audiod tried to capture a backtrace
for an absent device. Please review the main executable's load bias,
the empty name and the callback return value. TLS fields still use the
same placeholders as the dynamic loader. The updated C test failed
statically and passed dynamically before this change. Both passed after
it in a six-CPU AArch64 guest. Rust backtrace capture and caught panics
worked on the main thread and a spawned thread with the patched libc.

### Review note for 256

Please review the point at which relibc publishes its auxiliary vector.
Dynamic libraries need it during initialization. On AArch64 Redox a
missing AT_SECURE causes gdk-pixbuf-query-loaders to abort in GLib.

This change takes the post-exec IDs from redox-rt once, so later ID
changes cannot alter the answer. It preserves any explicit secure flag
and works with existing exec callers. The getauxval regression passed
with both static and dynamic linking. A full QEMU boot passed after
changing only libc.so on a copy of the failing image. The unequal-ID
branches still need a dedicated process-manager integration test.
