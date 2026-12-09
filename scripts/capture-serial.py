#!/usr/bin/env python3
"""Raw 8N1 serial capture with unbuffered logging and bounded terminal output.

Ctrl-] exits locally. A stalled terminal display must not stop serial reads or
the log. No third-party serial module is required; baud rates use Linux's
termios constants (including B1500000).
"""
import argparse
import fcntl
import os
from pathlib import Path
import selectors
import signal
import sys
import termios
import time
import tty

ROOT = Path(__file__).resolve().parent.parent
DISPLAY_LIMIT = 64 * 1024


def configure_serial(fd, baud):
    speed = getattr(termios, f"B{baud}", None)
    if speed is None:
        raise ValueError(f"unsupported termios baud rate: {baud}")
    previous = termios.tcgetattr(fd)
    config = termios.tcgetattr(fd)
    config[0] = 0
    config[1] = 0
    config[2] &= ~(termios.CSIZE | termios.PARENB | termios.CSTOPB | termios.CRTSCTS | termios.HUPCL)
    config[2] |= termios.CS8 | termios.CREAD | termios.CLOCAL
    config[3] = 0
    config[4] = speed
    config[5] = speed
    config[6][termios.VMIN] = 1
    config[6][termios.VTIME] = 0
    termios.tcsetattr(fd, termios.TCSANOW, config)
    return previous


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("device", nargs="?", default="/dev/ttyUSB0")
    parser.add_argument("baud", nargs="?", type=int, default=1500000)
    parser.add_argument("logfile", nargs="?", type=Path, default=ROOT / ".build/pinebookpro-raw.log")
    parser.add_argument("--seconds", type=float, help="optional capture duration")
    args = parser.parse_args()
    speed = getattr(termios, f"B{args.baud}", None)
    if speed is None:
        parser.error("this termios implementation does not expose the requested baud rate")
    if args.seconds is not None and args.seconds <= 0:
        parser.error("capture duration must be positive")
    args.logfile.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(args.device, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    saved_serial = None
    saved_stdin = None
    saved_outputs = {}
    stopped = False
    received = 0
    display_dropped = 0

    def stop(_signum, _frame):
        nonlocal stopped
        stopped = True

    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise SystemExit("serial port is locked; close the old capture session first")
        # TCSANOW preserves queued data; do not flush a running machine's log.
        saved_serial = configure_serial(fd, args.baud)
        if sys.stdin.isatty():
            saved_stdin = termios.tcgetattr(sys.stdin.fileno())
            tty.setraw(sys.stdin.fileno(), termios.TCSANOW)
        saved_outputs = {fd: fcntl.fcntl(fd, fcntl.F_GETFL) for fd in (1, 2)}
        for output_fd in saved_outputs:
            os.set_blocking(output_fd, False)
        signal.signal(signal.SIGINT, stop)
        signal.signal(signal.SIGTERM, stop)
        selector = selectors.PollSelector()
        selector.register(fd, selectors.EVENT_READ, "serial")
        selector.register(sys.stdin.fileno(), selectors.EVENT_READ, "stdin")
        display = bytearray()
        transmit = bytearray()
        deadline = None if args.seconds is None else time.monotonic() + args.seconds
        with args.logfile.open("ab", buffering=0) as log:
            try:
                os.write(2, f"Capturing {args.device} at {args.baud} 8N1 to {args.logfile}; Ctrl-] exits.\r\n".encode())
            except BlockingIOError:
                pass
            while not stopped and (deadline is None or time.monotonic() < deadline):
                for event, mask in selector.select(0.1):
                    if event.data == "serial":
                        if mask & selectors.EVENT_READ:
                            try:
                                data = os.read(fd, 65536)
                            except BlockingIOError:
                                data = None
                            if data == b"":
                                raise OSError("serial device disconnected")
                            if data:
                                remaining = memoryview(data)
                                while remaining:
                                    count = log.write(remaining)
                                    if not count:
                                        raise OSError("serial log write made no progress")
                                    remaining = remaining[count:]
                                received += len(data)
                                display.extend(data)
                                if len(display) > DISPLAY_LIMIT:
                                    dropped = len(display) - DISPLAY_LIMIT
                                    del display[:dropped]
                                    display_dropped += dropped
                        if mask & selectors.EVENT_WRITE and transmit:
                            try:
                                count = os.write(fd, transmit)
                                del transmit[:count]
                            except BlockingIOError:
                                pass
                    elif event.data == "stdin":
                        data = os.read(sys.stdin.fileno(), 4096)
                        if not data:
                            selector.unregister(sys.stdin.fileno())
                        elif b"\x1d" in data:
                            stopped = True
                        else:
                            transmit.extend(data)
                if display:
                    try:
                        count = os.write(sys.stdout.fileno(), display)
                        del display[:count]
                    except (BlockingIOError, BrokenPipeError):
                        pass
                selector.modify(fd, selectors.EVENT_READ |
                                (selectors.EVENT_WRITE if transmit else 0), "serial")
            os.fsync(log.fileno())
        selector.close()
    finally:
        if saved_outputs:
            try:
                os.write(2, f"\r\nCaptured {received} bytes; display dropped {display_dropped} bytes; log preserved.\r\n".encode())
            except (BlockingIOError, BrokenPipeError):
                pass
        if saved_stdin is not None:
            termios.tcsetattr(sys.stdin.fileno(), termios.TCSANOW, saved_stdin)
        for output_fd, flags in saved_outputs.items():
            fcntl.fcntl(output_fd, fcntl.F_SETFL, flags)
        if saved_serial is not None:
            try:
                termios.tcsetattr(fd, termios.TCSANOW, saved_serial)
            except OSError:
                pass  # A physically disconnected adapter may reject restore.
        os.close(fd)


if __name__ == "__main__":
    try:
        main()
    except OSError as error:
        raise SystemExit(f"serial capture: {error}")
