#!/usr/bin/env python3
"""Get Pinebook Pro diagnostics over Wi-Fi when only UART input works.

Requires an idle, logged-in Ion console and the full image or pbp-report.
No login, reset or service changes. The serial daemon must own the board UART.
"""
import argparse
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import socket
import stat
import tempfile
import time

REDOX = Path(__file__).resolve().parents[1] / "redox"
EXPECTED = {
    "status": b"Redox ",
    "native": b"Redox ",
    "profiled": b"0:Found no CPUs with profiling enabled, exiting",
    "static": b"0:Name: ",
    "dynamic": b"0:Name: ",
    "unwind": b"0:PBP_UNWIND_OK",
    "cxx": b"0:PBP_CXX_OK",
    "wake": b"0:PBP_WAKE_OK PMU_WAKEUP_CFG1 ",
    "timeout": b"0:PBP_TIMEOUT_OK PMU_WAKEUP_CFG4,TIMEOUT_CNT ",
    "go": b"0:PBP_GO_OK redox arm64 ",
    "apps": b"0:{",
    "slots": b"0:disk: /scheme/disk.",
}

CHECKS = """uname -a; uptime; lscpu | head -12; lsusb; redox-slot status; redox-slot boot-ls redox; lsblk;
echo resume_count; cat /scheme/sys/resume_count /scheme/power/{ac,battery,thermal,typec,wake};
cat /scheme/camera/info /scheme/spinor/info; ls /scheme | grep -E "^(mali|spinor|wifi|network.wifi|audio|audiohw|bluetooth)$";
sha256sum /usr/lib/boot/{kernel,initfs} /usr/lib/drivers/rk3399-{powerd,audiod,mmcd,wifid} /usr/bin/{profiled,redoxfs,redox-slot};
grep -Ei "panicked at|FUSB302 .*timeout|profiling enabled|cpufreq: .*timeout|suspend: freeze ended|suspend: park-test:" /scheme/sys/log | tail -12"""


# Pinebook Pro only. PMUGRF GPIO1A mux and bias, GPIO1 direction and
# external input. Sample the input around the two power scheme reads.
LID_CHECKS = ("uname -a; devmem 0xff320010; devmem 0xff320050; "
              "devmem 0xff730004; devmem 0xff730050; "
              "cat /scheme/power/lid /scheme/power/backlight; devmem 0xff730050")


def lid_snapshot(report):
    def values(pattern, count=1):
        result = re.findall(pattern, report, re.MULTILINE)
        if len(result) != count:
            raise ValueError("Incomplete or ambiguous Pinebook lid report")
        return result

    def bits(register, shift, mask, count=1):
        rows = values(rf"^0x{register}: ([a-fA-F0-9]{{8}})$", count)
        return [(int(row, 16) >> shift) & mask for row in rows]

    before, after = bits("ff730050", 1, 1, 2)
    return dict(mux=bits("ff320010", 2, 3)[0],
                bias=("disabled", "pull-up", "pull-down", "hold")[bits("ff320050", 2, 3)[0]],
                direction=("input", "output")[bits("ff730004", 1, 1)[0]],
                level_before=before, level_after=after,
                lid=values(r"^state=(open|closed)$")[0],
                brightness=int(values(r"^brightness=([0-9]{1,3})$")[0]))


def command(board, host, port, marker, *, packages=False, lid=False):
    # Keep the command a single Ion line. Only the diagnostic output
    # travels over TCP. The board does not accept commands over Wi-Fi.
    checks = "uname -a; pkg --yes list" if packages else CHECKS.replace("\n", " ")
    if lid:
        checks = LID_CHECKS
    sender = (
        "import socket,sys;"
        "s=socket.socket();"
        f"s.bind(('{board}',{port}));s.listen(1);s.settimeout(20);"
        "c,a=s.accept();c.settimeout(15);"
        f"a[0]=='{host}' or sys.exit(1);"
        "b=sys.stdin.buffer.read(65536);"
        f"c.sendall(b'{marker}'+len(b).to_bytes(4,'big')+b);c.close()"
    )
    return f"""bash -c '{checks}' | python3 -c "{sender}"\r""".encode()


def native_command(board, host, port, marker):
    return f"/usr/bin/pbp-report {board}:{port} {host} {marker}\r".encode()


def light_snapshot(report):
    """Require counters from all six CPUs before asking the board to sleep."""
    def fields(pattern):
        values = re.findall(pattern, report, re.MULTILINE)
        if len(values) != 1:
            raise ValueError("Missing or ambiguous light sleep data. Check the trial reporter version.")
        return values[0]

    cpus = re.findall(r"^cpu(\d+) (\d+(?: \d+){3,})$", report, re.MULTILINE)
    ticks = {int(i): sum(map(int, counters.split()[:4])) for i, counters in cpus}
    if len(cpus) != 6 or ticks.keys() != set(range(6)):
        raise ValueError("Expected one CPU status line for each of the six cores")
    resumes = int(fields(r"^\[sys/resume_count\]\n(\d+)$"))
    brightness = int(fields(r"^\[power/backlight\]\nbrightness=(\d+)$"))
    freezes, parks = fields(r"^\[sys/log\]\nfreezes=(\d+) parks=(\d+)$")
    return resumes, brightness, int(freezes), int(parks), ticks


def verify_light(before, report):
    resumes, brightness, freezes, parks, ticks = before
    current = light_snapshot(report)
    if current[:4] != (resumes, brightness, freezes + 1, parks):
        raise ValueError("Expected one new freeze, unchanged backlight and no deep resume or park test")
    if any(current[4][i] <= count for i, count in ticks.items()):
        raise ValueError("One or more CPU counters failed to advance")
    wakes = re.findall(r"^last_freeze=timer elapsed_ms=(\d+) waits=(\d+) restarted=5 total=5$",
                       report, re.MULTILINE)
    if len(wakes) != 1 or int(wakes[0][0]) < 3000 or int(wakes[0][1]) == 0:
        raise ValueError("Missing three-second timer wake with five restarted CPUs")


def test_command(board, host, port, marker, data, name):
    # The expected digest goes over the physical console. The network
    # peer cannot select which program runs or supply command arguments.
    if name not in EXPECTED or name in ("status", "native") or not data:
        raise ValueError("Expected a known, nonempty diagnostic")
    digest = hashlib.sha256(data).hexdigest()
    argv = "[p,p+'.data']" if name == "profiled" else "[p]"
    if name == "apps":
        argv = "['python3',p]"
    if name == "slots":
        argv = "[p,'status']"
    # Older daemons ignore unrecognised options and enter normal startup.
    if name in ("wake", "timeout"):
        option = f"--check-{name}"
        if option.encode() not in data or f"PBP_{name.upper()}_OK".encode() not in data:
            raise ValueError(f"Build rk3399-powerd with {option} support first")
        argv = f"[p,'{option}']"
    test = (
        "import socket,sys,os,hashlib,tempfile,subprocess;"
        "s=socket.socket();"
        f"s.bind(('{board}',{port}));s.listen(1);s.settimeout(20);"
        "c,a=s.accept();c.settimeout(15);"
        f"a[0]=='{host}' or sys.exit(1);"
        f"b=c.makefile('rb').read({len(data)});"
        f"hashlib.sha256(b).hexdigest()=='{digest}' or sys.exit(1);"
        f"d=tempfile.TemporaryDirectory();p=d.name+'/{name}';"
        "open(p,'xb').write(b);os.chmod(p,448);"
        f"r=subprocess.run({argv},capture_output=True);d.cleanup();"
        "out=str(r.returncode).encode()+b':'+r.stdout+r.stderr;"
        f"c.sendall(b'{marker}'+len(out).to_bytes(4,'big')+out);c.close()"
    )
    return f'python3 -c "{test}"\r'.encode()


def receive(stream, marker, name="status"):
    token = marker.encode()
    if stream.read(len(token)) != token:
        raise ValueError("Unexpected reply marker")
    header = stream.read(4)
    if len(header) != 4:
        raise ValueError("Missing response length")
    size = int.from_bytes(header, "big")
    if not 0 < size < 65536:
        raise ValueError("Empty or oversized status report")
    data = stream.read(size)
    if len(data) != size or not data.startswith(EXPECTED[name]):
        raise ValueError("Unexpected or incomplete board response")
    return data.decode(errors="replace")


def verify_packages(report, expected):
    rows = re.findall(r"^([0-9]+): ([a-zA-Z0-9_.+-]+)$", report, re.MULTILINE)
    names = [package for _, package in rows]
    if (not rows or [int(i) for i, _ in rows] != list(range(1, len(rows) + 1))
            or len(names) != len(set(names))):
        raise ValueError("Incomplete or duplicate package list")
    if sorted(names) != expected:
        missing = sorted(set(expected).difference(names))
        extra = sorted(set(names).difference(expected))
        raise ValueError(f"Package mismatch (missing {missing}, unexpected {extra})")


def query(board, host, fifo, name="status", data=None, *, freeze=False, packages=False, lid=False):
    port = 20000 + secrets.randbelow(30000)
    marker = secrets.token_hex(12)
    if name == "native":
        line = native_command(board, host, port, marker)
        if freeze:
            # Never write to either suspend file. Old kernels can interpret
            # unknown requests there as deep suspend.
            line = b"printf timeout=3 | cat > /scheme/power/freeze && " + line
    elif name == "status":
        line = command(board, host, port, marker, packages=packages, lid=lid)
    else:
        line = test_command(board, host, port, marker, data, name)
    fd = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)
    try:
        if not stat.S_ISFIFO(os.fstat(fd).st_mode):
            raise ValueError("Expected serial daemon FIFO")
        if len(line) > os.fpathconf(fd, "PC_PIPE_BUF") or os.write(fd, line) != len(line):
            raise OSError("Unable to send entire status request")
    finally:
        os.close(fd)

    deadline = time.monotonic() + 20
    while True:
        time.sleep(1)
        try:
            conn = socket.create_connection((str(board), port), timeout=3,
                                            source_address=(str(host), 0))
        except (ConnectionRefusedError, TimeoutError):
            if time.monotonic() >= deadline:
                raise TimeoutError("No reply. Check the UART login and hotspot addresses.")
            continue
        with conn:
            conn.settimeout(600 if name == "apps" else 25)
            if name not in ("status", "native"):
                conn.sendall(data)
            with conn.makefile("rb") as stream:
                return receive(stream, marker, name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", type=ipaddress.IPv4Address, default="10.42.0.139")
    parser.add_argument("--host", type=ipaddress.IPv4Address, default="10.42.0.1")
    parser.add_argument("--fifo", type=Path, default=Path.home() / ".cache/pbp-serial/in.fifo")
    parser.add_argument("--redox", type=Path, default=REDOX, help="generated build checkout")
    tests = parser.add_mutually_exclusive_group()
    tests.add_argument("--native", action="store_true",
                       help="request a read-only report using the optional standalone pbp-report")
    tests.add_argument("--lid", action="store_true",
                       help="sample GPIO1_A1 and powerd on a running Pinebook Pro full image")
    tests.add_argument("--check-packages", type=Path, metavar="RESULT",
                       help="compare pkg list with the full QEMU package-test result")
    tests.add_argument("--check-apps", type=Path, metavar="MANIFEST",
                       help="compare program and launcher trees with application_inventory.py output")
    tests.add_argument("--test-light", action="store_true",
                       help="use the trial reporter to verify one three-second power/freeze cycle")
    tests.add_argument("--test-profiled", action="store_true",
                        help="test staged profiled in a temporary directory on a non-profiling kernel")
    tests.add_argument("--test-runtime", action="store_true",
                       help="build and run temporary program header and unwinding tests")
    tests.add_argument("--test-go", action="store_true",
                       help="use host:go for the AArch64 timer and pipe test")
    tests.add_argument("--test-slots", action="store_true",
                       help="run the staged redox-slot status in a temporary directory")
    tests.add_argument("--test-wake", action="store_true",
                       help="arm, read back and restore the power-key wake bit without sleeping")
    tests.add_argument("--test-timeout", action="store_true",
                       help="arm, read back and restore the PMU timer without sleeping")
    args = parser.parse_args()
    endpoint = args.board, args.host, args.fifo
    try:
        if args.native:
            print(query(*endpoint, "native"), end="")
        elif args.lid:
            print(json.dumps(lid_snapshot(query(*endpoint, lid=True)), sort_keys=True))
        elif args.check_packages:
            result = json.loads(args.check_packages.read_text())
            expected = result.get("installed_packages")
            if result.get("status") != "passed" or not expected:
                raise ValueError("Expected a passing QEMU package test")
            report = query(*endpoint, packages=True)
            verify_packages(report, expected)
            print(report.splitlines()[0])
            print(f"Verified {len(expected)} installed package names")
        elif args.check_apps:
            expected = json.loads(args.check_apps.read_text())
            data = Path(__file__).with_name("application_inventory.py").read_bytes()
            actual = json.loads(query(*endpoint, "apps", data)[2:])
            print(json.dumps(actual, indent=2, sort_keys=True))
            if actual != expected:
                changed = [name for name in sorted(set(expected) | set(actual))
                           if expected.get(name) != actual.get(name)]
                raise ValueError(f"Application inventory differs: {', '.join(changed)}")
        elif args.test_light:
            before = light_snapshot(query(*endpoint, "native"))
            report = query(*endpoint, "native", freeze=True)
            print(report, end="")
            verify_light(before, report)
            print("PBP_LIGHT_OK")
        elif args.test_go:
            from runtime_probes import build_go_probe

            with tempfile.TemporaryDirectory() as directory:
                data = build_go_probe(args.redox.resolve(), Path(directory)).read_bytes()
                print(query(*endpoint, "go", data), end="")
                print("go-probe", hashlib.sha256(data).hexdigest())
        elif args.test_slots:
            path = args.redox / "recipes/core/base/target/aarch64-unknown-redox/stage/usr/bin/redox-slot"
            data = path.read_bytes()
            print(query(*endpoint, "slots", data), end="")
            print("redox-slot", hashlib.sha256(data).hexdigest())
        elif args.test_runtime:
            from runtime_probes import PROBES, build_probe

            with tempfile.TemporaryDirectory() as directory:
                for kind in PROBES:
                    data = build_probe(args.redox.resolve(), kind, Path(directory)).read_bytes()
                    query(*endpoint, kind, data)
                    print(kind, "passed", hashlib.sha256(data).hexdigest(), flush=True)
        elif args.test_profiled:
            path = args.redox / "recipes/core/profiled/target/aarch64-unknown-redox/stage/usr/bin/profiled"
            print(query(*endpoint, "profiled", path.read_bytes()), end="")
        elif args.test_wake or args.test_timeout:
            path = args.redox.resolve().parent / ".build/redox-cargo-target/aarch64-unknown-redox/release/rk3399-powerd"
            data = path.read_bytes()
            print(query(*endpoint, "wake" if args.test_wake else "timeout", data), end="")
            print("rk3399-powerd", hashlib.sha256(data).hexdigest())
        else:
            print(query(*endpoint), end="")
    except (OSError, ValueError) as error:
        parser.exit(1, f"pbp-status: {error}\n")
