#!/bin/sh
# Wrapper around Chromium for container environments where user namespaces /
# CAP_SYS_ADMIN are not available for the Chromium sandbox.
exec /usr/bin/chromium --no-sandbox "$@"
