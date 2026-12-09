#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
device=${1:-/dev/ttyUSB0}
baud=${2:-1500000}
logfile=${3:-"$root/.build/pinebookpro-serial.log"}
mkdir -p "$(dirname "$logfile")"
exec picocom --baud "$baud" --flow n --parity n --databits 8 --stopbits 1 \
    --logfile "$logfile" "$device"
