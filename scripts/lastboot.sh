#!/usr/bin/env bash
# Print the serial log since the last bootloader start, ANSI-stripped.
log=~/.cache/pbp-serial/serial.log
off=$(grep -abo "Redox OS Bootloader" "$log" | tail -1 | cut -d: -f1)
tail -c +"${off:-0}" "$log" | tr '\r' '\n' | sed 's/\x1b\[[0-9;?]*[a-zA-Z]//g; s/\x1b\][^\x07]*\x07//g' | grep -av '^live: \|^$'
