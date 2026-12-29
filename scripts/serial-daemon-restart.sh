#!/usr/bin/env bash
# Restart the logger independently of the calling shell and wait until ready.
exec python3 "$(dirname "$0")/board_serial.py" "$@"
