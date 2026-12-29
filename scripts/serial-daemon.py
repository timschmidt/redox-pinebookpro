#!/usr/bin/env python3
"""Append console output to a log and forward commands from a FIFO.

Write a line "\\x00BAUD <rate>\\n" to switch speeds. Use sercmd.py for
interactive commands. A reconnected adapter starts with an empty FIFO.
"""
import argparse
import fcntl
import os
from pathlib import Path
import select
import stat
import termios
import time

import serial

import board_serial


def record(state, name, value):
    path = state / name
    temp = path.with_suffix(".tmp")
    temp.write_text(str(value))
    temp.replace(path)


def transmit(s, pending, log, args):
    baud = b"\x00BAUD "
    while pending:
        if pending.startswith(baud):
            if b"\n" not in pending:
                if len(pending) <= 16:
                    return pending
                raise ValueError("Unterminated baud control")
            line, pending = pending.split(b"\n", 1)
            try:
                s.baudrate = int(line[len(baud):])
            except (OSError, termios.error) as exc:
                raise serial.SerialException("UART speed change failed") from exc
            # PySerial may update its cached baud before configuring
            # the tty. Remember only successfully applied changes.
            args.baud = s.baudrate
            record(args.log.parent, "baud", s.baudrate)
            log.write(b"\n[serial-daemon: baud %d]\n" % s.baudrate)
            continue
        if baud.startswith(pending):
            return pending
        # Pace writes for small DW UART FIFOs and slow boot consoles.
        end = pending.find(b"\0", 1)
        count = min(16, end if end != -1 else len(pending))
        try:
            s.write(pending[:count])
            s.flush()
        except (OSError, termios.error) as exc:
            # tcdrain raises termios.error if the adapter disappears
            # after write. On Linux this is independent of OSError.
            raise serial.SerialException("UART write failed") from exc
        pending = pending[count:]
        time.sleep(0.004)
    return b""


def exchange(args, s, log, retry):
    state = args.log.parent
    fd = os.open(args.fifo, os.O_RDWR | os.O_NONBLOCK)
    try:
        if not stat.S_ISFIFO(os.fstat(fd).st_mode):
            raise ValueError("Expected the serial daemon FIFO")
        record(state, "port", os.path.abspath(args.port))
        record(state, "baud", s.baudrate)
        record(state, "daemon.pid", os.getpid())
        if retry:
            log.write(b"\n[serial-daemon: reconnected]\n")
        pending = b""
        while True:
            ready, _, _ = select.select([s.fileno(), fd], [], [])
            if s.fileno() in ready:
                block = s.read(65536)
                if block:
                    log.write(block)
            if fd in ready:
                pending = transmit(s, pending + os.read(fd, 65536), log, args)
    finally:
        os.close(fd)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--port", default=board_serial.port())
    p.add_argument("--baud", type=int, default=1500000)
    p.add_argument("--log", type=Path, default=board_serial.STATE / "serial.log")
    p.add_argument("--fifo", type=Path, default=board_serial.STATE / "in.fifo")
    args = p.parse_args()
    state = args.log.parent
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (state / "daemon.lock").open("a") as lock, args.log.open("ab", buffering=0) as log:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if not args.fifo.exists():
            os.mkfifo(args.fifo, 0o600)
        retry = False
        while True:
            try:
                s = serial.Serial(args.port, args.baud, timeout=0, exclusive=True)
            except (serial.SerialException, termios.error):
                if not retry:
                    raise
                time.sleep(1)
                continue
            with s:
                try:
                    exchange(args, s, log, retry)
                except serial.SerialException:
                    # Close the command FIFO while unplugged. Discard any
                    # partial control or transfer rather than replaying it.
                    log.write(b"\n[serial-daemon: disconnected]\n")
                    retry = True
            time.sleep(0.5)


if __name__ == "__main__":
    main()
