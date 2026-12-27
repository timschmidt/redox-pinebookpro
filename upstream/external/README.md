# External component review

All queues are pending human review under the [staging rules](../README.md).
Each uutils series targets the named repository's main branch at the
commit in its manifest. Changes retain the original authors and Claude
trailers. Codex assisted with splitting, formatting, adapting context,
dependency resolution and local testing. No issues or requests were filed.

| Series | Scope and dependencies | Local Linux checks |
| --- | --- | --- |
| [sed](uutils-sed/) | NUL-delimited records, then case conversion. New cases follow existing upstream tests. | 1,214 passed, 2 ignored |
| [diffutils](uutils-diffutils/) | Compare and merge behavior, cmp limit, output styles. Formatting folded into the originating changes. | 1,158 passed |
| [findutils](uutils-findutils/) | User and group lookups | 14 passed with the names filter |
| [hostname](uutils-hostname/) | Redox networking declarations and hostname handling | 1 passed |
| [util-linux](uutils-util-linux/) | One utility per change. Review dmesg backlog after kernel log support. Split logger, look and whereis with their own manifests and tests. | 99 passed, 2 ignored with the changed utilities enabled |
| [procps](uutils-procps/) | Review process parsing before the consumers. The port's private sysinfo override is removed. Cargo reconciled a stale thiserror lock entry. | 6 killall tests passed with free, top, w, pgrep, vmstat and killall enabled |
| [sysinfo](sysinfo/) | Targets [jackpot51/sysinfo redox-0.39](https://github.com/jackpot51/sysinfo/tree/redox-0.39), the source of the port's backend. | Test executables built. Existing cpu.rs formatting differences remain. |

Reproduce with `cargo test --locked` for sed, diffutils and hostname.
Use `cargo test --locked names` for findutils. The util-linux default
build also needs libsmartcols development headers, absent on the test host.
The focused commands were run with the following selections.

```sh
# util-linux
cargo test --locked --no-default-features --features cal,renice,dmesg,getopt,column,lscpu,flock,whereis,look,logger,last,script
# procps
cargo test --locked --no-default-features --features free,top,w,pgrep,vmstat,killall test_killall
# sysinfo
cargo test --no-run
```

Linux checks do not exercise Redox-only paths. Before considering a
proposal, test on the target, add missing regression coverage, check
Clippy and the project's CI matrix, and compare against the latest
upstream branch. In particular, procps needs a released sysinfo with the
Redox backend for the full process and CPU behavior. The new utilities
and larger diff formats require prior scope agreement with maintainers.

## Target checks and timestamp support

* [filetime](filetime/) targets [alexcrichton/filetime](https://github.com/alexcrichton/filetime)
  0.2.30. Review the path and handle setters together. Twelve Linux tests
  passed. Verify symlink behavior and both timestamps on Redox.
* [filetime 0.2.24](filetime-0.2.24/) is a separate backport for the
  extrautils pin in [jackpot51/filetime](https://github.com/jackpot51/filetime).
  Only patch replay was checked. Do not stack the two versions.

The other eight series passed `scripts/redox-cargo.sh check --offline`
from their patched checkouts using the port toolchain and cached dependencies.
Use the feature flags above for procps and util-linux. The latter and
hostname update rustix to 1.1.7 for libc 0.2.192. The procps changes
follow the new character-based RunState and Duration uptime APIs.
Warnings remain, including in pgrep. Cross-checking does not establish
linkability or runtime behavior.
