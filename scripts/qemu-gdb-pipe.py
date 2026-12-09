#!/usr/bin/env python3
"""Bridge GDB's remote-pipe stdin/stdout to a QEMU pipe chardev.

In GDB: target remote | scripts/qemu-gdb-pipe.py OUTPUT_DIRECTORY/gdb
Run test-redox-qemu.py with --gdb-pipe first. No network sockets are needed.
"""
import os
from pathlib import Path
import selectors
import sys


def main():
    if len(sys.argv) != 2:
        raise SystemExit("expected QEMU GDB pipe base path")
    base = Path(sys.argv[1])
    with open(str(base) + ".out", "rb", buffering=0) as incoming, \
            open(str(base) + ".in", "wb", buffering=0) as outgoing:
        selector = selectors.DefaultSelector()
        selector.register(sys.stdin.buffer, selectors.EVENT_READ, outgoing)
        selector.register(incoming, selectors.EVENT_READ, sys.stdout.buffer)
        try:
            while True:
                for event, _ in selector.select():
                    data = os.read(event.fileobj.fileno(), 65536)
                    if not data:
                        return
                    event.data.write(data)
                    event.data.flush()
        finally:
            selector.close()


if __name__ == "__main__":
    main()
