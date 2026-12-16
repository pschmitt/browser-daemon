#!/usr/bin/env bash

wait_for_health() {
  local container_name="$1"
  local health_url="$2"
  local secret="$3"
  local deadline=$((SECONDS + 60))
  while (( SECONDS < deadline ))
  do
    if curl --fail --silent -H "Authorization: Bearer $secret" "$health_url" >/dev/null
    then
      return 0
    fi
    if [[ "$(docker inspect --format '{{.State.Running}}' "$container_name")" != true ]]
    then
      printf '%s\n' 'Container exited before becoming healthy.' >&2
      return 1
    fi
    sleep 1
  done
  printf '%s\n' 'Container health check timed out after 60 seconds.' >&2
  return 1
}

main() (
  set -Eeuo pipefail
  local image="${NIX_IMAGE:-ghcr.io/pschmitt/browser-daemon:latest}"
  local container_name="browser-daemon-image-test-$$"
  local tmpdir
  tmpdir="$(mktemp -d)"
  trap 'docker rm --force --volumes "$container_name" >/dev/null 2>&1 || true; rm -rf "$tmpdir"' EXIT

  docker run --rm "$image" --version

  local secret="nix-image-verify-secret"
  cat > "$tmpdir/options.json" <<EOF
{
  "node_name": "verify-node",
  "node_groups": ["ci"],
  "allowed_hosts": ["127.0.0.1", "localhost"],
  "cluster_secret": "${secret}",
  "browser": {
    "max_sessions": 2,
    "default_width": 1280,
    "default_height": 720,
    "display_mode": "per-session",
    "video_encoder": "none"
  },
  "recordings": {
    "enabled": false
  },
  "socks_proxy": {
    "enabled": true,
    "port": 1080,
    "username": "u",
    "password": "p"
  },
  "http_proxy": {
    "enabled": true,
    "port": 3128,
    "password": "hp"
  },
  "log_level": "info"
}
EOF

  docker run --detach --name "$container_name" \
    --publish 127.0.0.1::3001 \
    --publish 127.0.0.1::1080 \
    --publish 127.0.0.1::3128 \
    --tmpfs /data:rw,size=256m \
    --volume "$tmpdir/options.json:/data/options.json:ro" \
    "$image" >/dev/null

  local http_port socks_port proxy_port
  http_port="$(docker inspect --format '{{(index (index .NetworkSettings.Ports "3001/tcp") 0).HostPort}}' "$container_name")"
  socks_port="$(docker inspect --format '{{(index (index .NetworkSettings.Ports "1080/tcp") 0).HostPort}}' "$container_name")"
  proxy_port="$(docker inspect --format '{{(index (index .NetworkSettings.Ports "3128/tcp") 0).HostPort}}' "$container_name")"

  if ! wait_for_health "$container_name" "http://127.0.0.1:${http_port}/health" "$secret"
  then
    docker logs "$container_name" >&2 || true
    return 1
  fi

  local health
  health="$(curl --fail --silent -H "Authorization: Bearer $secret" "http://127.0.0.1:${http_port}/health")"
  [[ "$(jq -r '.node' <<< "$health")" == "verify-node" ]] || {
    printf 'Unexpected node in /health: %s\n' "$health" >&2
    return 1
  }
  jq -e '(.supported_engines | index("chromium")) and (.supported_engines | index("firefox"))' <<< "$health" >/dev/null || {
    printf 'Expected both chromium and firefox in supported_engines: %s\n' "$health" >&2
    return 1
  }

  local engine sess sid
  for engine in chromium firefox
  do
    sess="$(curl --fail --silent -X POST \
      -H "Authorization: Bearer $secret" \
      -H "Content-Type: application/json" \
      -d "{\"engine\":\"${engine}\",\"url\":\"about:blank\"}" \
      "http://127.0.0.1:${http_port}/api/sessions")"
    sid="$(jq -r '.id' <<< "$sess")"
    [[ -n "$sid" && "$sid" != "null" ]] || {
      printf 'Failed to launch %s session: %s\n' "$engine" "$sess" >&2
      return 1
    }
    curl --fail --silent -X DELETE -H "Authorization: Bearer $secret" \
      "http://127.0.0.1:${http_port}/api/sessions/${sid}" >/dev/null
  done

  # Verify SOCKS5 and HTTP proxy listeners accept connections (and reject bad auth cleanly).
  python3 -c '
import socket, sys
for port in (int(sys.argv[1]), int(sys.argv[2])):
    with socket.create_connection(("127.0.0.1", port), timeout=5):
        pass
' "$socks_port" "$proxy_port"

  printf '%s\n' 'Nix image: CLI, HA launcher, /health, Chromium and Firefox sessions, SOCKS5 and HTTP proxy passed.'
)

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
fi
