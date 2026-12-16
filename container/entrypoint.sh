#!/bin/sh
set -eu

if [ "$#" -gt 0 ]; then
    exec /usr/bin/browser-daemon "$@"
fi

if [ -f /data/options.json ]; then
    exec /usr/bin/python3 /usr/local/lib/browser-daemon/ha_launcher.py
fi

exec /usr/bin/browser-daemon run \
    --bind 0.0.0.0:3001 \
    --display-mode per-session \
    --chromium /usr/local/bin/chromium-wrapper \
    --xdotool /usr/bin/xdotool \
    --profile-dir /var/lib/browser-daemon/profiles \
    --recordings-dir /var/lib/browser-daemon/recordings
