"""Linux host helpers for the single Pinebook serial console."""
import argparse
import os
from pathlib import Path
import select
import signal
import stat
import subprocess
import sys
import time

STATE = Path.home() / ".cache/pbp-serial"
BY_ID = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0"
DAEMON = Path(__file__).resolve().with_name("serial-daemon.py")


def saved(name, default):
    try:
        return (STATE / name).read_text().strip() or default
    except FileNotFoundError:
        return default


def port():
    # Once selected, wait for the same by-id link after a replug. Never
    # switch to a different USB UART that inherited its ttyUSB number.
    return saved("port", BY_ID if os.path.exists(BY_ID) else "/dev/ttyUSB0")


def send(data):
    """Send one command atomically. Never wait for an absent reader."""
    if not data:
        return
    fd = os.open(STATE / "in.fifo", os.O_WRONLY | os.O_NONBLOCK)
    try:
        if not stat.S_ISFIFO(os.fstat(fd).st_mode):
            raise ValueError("Expected the serial daemon FIFO")
        if len(data) > os.fpathconf(fd, "PC_PIPE_BUF") or os.write(fd, data) != len(data):
            raise ValueError("Serial command does not fit in one FIFO write")
    finally:
        os.close(fd)


def stop():
    """Stop only a live instance of this script, including a legacy logger."""
    pid = int(saved("daemon.pid", "0"))
    if pid <= 1:
        return
    try:
        fd = os.pidfd_open(pid)
    except ProcessLookupError:
        return
    try:
        proc = Path("/proc") / str(pid)
        argv = (proc / "cmdline").read_bytes().split(b"\0")
        if (len(argv) < 2 or not Path(os.fsdecode(argv[0])).name.startswith("python")
                or (proc / "cwd" / os.fsdecode(argv[1])).resolve() != DAEMON):
            return
        signal.pidfd_send_signal(fd, signal.SIGTERM)
        if not select.select([fd], [], [], 3)[0]:
            raise TimeoutError("Serial daemon did not close its port")
    except (FileNotFoundError, ProcessLookupError):
        return
    finally:
        os.close(fd)


def restart(baud, device):
    STATE.mkdir(parents=True, exist_ok=True)
    if baud <= 0 or not Path(device).is_char_device():
        raise ValueError(f"Check UART device {device} and baud {baud}")
    stop()
    output = STATE.parent / "pbp-serial-daemon.out"
    with output.open("ab") as log:
        proc = subprocess.Popen([sys.executable, DAEMON, "--baud", str(baud), "--port", device],
                                start_new_session=True, stdin=subprocess.DEVNULL, stdout=log,
                                stderr=subprocess.STDOUT)
    deadline = time.monotonic() + 5
    while proc.poll() is None:
        if saved("daemon.pid", "") == str(proc.pid):
            print(f"serial daemon pid {proc.pid} port {device} baud {baud}")
            return
        if time.monotonic() >= deadline:
            proc.terminate()
            proc.wait()
            break
        time.sleep(0.05)
    raise OSError(f"Serial logger failed to start. Check {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baud", type=int, nargs="?", default=saved("baud", "1500000"))
    parser.add_argument("--port", default=port())
    args = parser.parse_args()
    try:
        restart(args.baud, os.path.abspath(args.port))
    except (OSError, ValueError) as exc:
        parser.exit(1, f"serial logger: {exc}\n")
