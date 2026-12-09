#!/usr/bin/env bash
# (Re)start the Pinebook Pro serial daemon. Optional arg: baud.
d=~/.cache/pbp-serial
if [[ -f $d/daemon.pid ]] && kill -0 "$(cat $d/daemon.pid)" 2>/dev/null; then
    kill "$(cat $d/daemon.pid)"; sleep 0.5
fi
baud=${1:-$(cat $d/baud 2>/dev/null || echo 1500000)}
nohup python3 "$(dirname "$0")/serial-daemon.py" --baud "$baud" > ~/.cache/pbp-serial-daemon.out 2>&1 &
sleep 0.5
echo "serial daemon pid $(cat $d/daemon.pid) baud $baud"
