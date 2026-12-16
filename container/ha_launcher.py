#!/usr/bin/env python3
"""Translate Home Assistant app options (/data/options.json) into browser-daemon arguments."""

from __future__ import annotations

import ipaddress
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from typing import Any

OPTIONS_PATH = Path("/data/options.json")
DATA_DIR = Path("/data")
SECRETS_DIR = Path("/run/browser-daemon")
BROWSER_DAEMON_BIN = os.environ.get("BROWSER_DAEMON_BIN", "/usr/bin/browser-daemon")
CHROMIUM_BIN = os.environ.get("BROWSER_DAEMON_CHROMIUM_BIN", "/usr/local/bin/chromium-wrapper")
FIREFOX_BIN = os.environ.get("BROWSER_DAEMON_FIREFOX_BIN", "")
XDOTOOL_BIN = os.environ.get("BROWSER_DAEMON_XDOTOOL_BIN", "/usr/bin/xdotool")
XVFB_BIN = os.environ.get("BROWSER_DAEMON_XVFB_BIN", "/usr/bin/Xvfb")
FFMPEG_BIN = os.environ.get("BROWSER_DAEMON_FFMPEG_BIN", "/usr/bin/ffmpeg")
CHROMIUM_ADBLOCK_DIR = os.environ.get("BROWSER_DAEMON_CHROMIUM_ADBLOCK", "")
FIREFOX_ADBLOCK_XPI = os.environ.get("BROWSER_DAEMON_FIREFOX_ADBLOCK", "")
BIND_PORT = 3001


class ConfigError(ValueError):
    """Raised when the app options contain an invalid combination."""


def _str(value: Any) -> str:
    if value is None:
        return ""
    return str(value).strip()


def _str_list(value: Any) -> list[str]:
    if not isinstance(value, list):
        return []
    out: list[str] = []
    for item in value:
        text = _str(item)
        if text:
            out.append(text)
    return out


def _write_secret(secrets_dir: Path, name: str, content: str) -> Path:
    secrets_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(secrets_dir, 0o700)
    path = secrets_dir / name
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.write(fd, content.encode("utf-8"))
    finally:
        os.close(fd)
    os.chmod(path, 0o600)
    return path


def _supervisor_get(endpoint: str, token: str) -> dict[str, Any] | None:
    req = urllib.request.Request(
        f"http://supervisor{endpoint}",
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=3) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
    except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, OSError):
        return None
    data = payload.get("data")
    return data if isinstance(data, dict) else None


def discover_ha_allowed_hosts(
    supervisor_token: str | None = None,
    hostname: str | None = None,
) -> list[str]:
    """Discover local hostnames and IPs so the HA Web UI and integration work out of the box."""
    hosts: list[str] = []

    def add(candidate: Any) -> None:
        raw = _str(candidate).rstrip(".")
        if not raw:
            return
        # Strip CIDR suffix if present (e.g. "10.5.1.1/24").
        if "/" in raw:
            raw = raw.split("/", 1)[0]
        # Skip link-local or loopback (loopback is already allowed by browser-daemon).
        try:
            addr = ipaddress.ip_address(raw)
            if addr.is_loopback or addr.is_link_local or addr.is_unspecified:
                return
            normalized = f"[{addr}]" if addr.version == 6 else str(addr)
        except ValueError:
            normalized = raw.lower()
        if normalized not in hosts:
            hosts.append(normalized)

    add(hostname if hostname is not None else socket.gethostname())

    token = supervisor_token if supervisor_token is not None else os.environ.get("SUPERVISOR_TOKEN", "")
    if token:
        self_info = _supervisor_get("/addons/self/info", token)
        if self_info:
            add(self_info.get("hostname"))
            add(self_info.get("ip_address"))

        host_info = _supervisor_get("/host/info", token)
        if host_info:
            host_name = _str(host_info.get("hostname"))
            if host_name:
                add(host_name)
                if "." not in host_name:
                    add(f"{host_name}.local")

        net_info = _supervisor_get("/network/info", token)
        if net_info:
            for iface in net_info.get("interfaces") or []:
                if not isinstance(iface, dict):
                    continue
                for family in ("ipv4", "ipv6"):
                    fam = iface.get(family)
                    if isinstance(fam, dict):
                        for addr in fam.get("address") or []:
                            add(addr)

    return hosts


def build_command(
    options: dict[str, Any],
    *,
    data_dir: Path = DATA_DIR,
    secrets_dir: Path = SECRETS_DIR,
    auto_allowed_hosts: list[str] | None = None,
    shared_display: str | None = None,
) -> tuple[list[str], dict[str, str]]:
    """Build browser-daemon argv and environment overrides from app options."""
    profiles_dir = data_dir / "profiles"
    recordings_dir = data_dir / "recordings"
    profiles_dir.mkdir(parents=True, exist_ok=True)
    recordings_dir.mkdir(parents=True, exist_ok=True)

    argv: list[str] = [
        BROWSER_DAEMON_BIN,
        "run",
        "--bind",
        f"0.0.0.0:{BIND_PORT}",
        "--chromium",
        CHROMIUM_BIN,
        "--xvfb",
        XVFB_BIN,
        "--xdotool",
        XDOTOOL_BIN,
        "--ffmpeg",
        FFMPEG_BIN,
        "--video-ffmpeg",
        FFMPEG_BIN,
        "--profile-dir",
        str(profiles_dir),
        "--recordings-dir",
        str(recordings_dir),
    ]
    if CHROMIUM_ADBLOCK_DIR:
        argv.extend(["--chromium-adblock", CHROMIUM_ADBLOCK_DIR])
    if FIREFOX_BIN:
        argv.extend(["--firefox", FIREFOX_BIN])
    if FIREFOX_ADBLOCK_XPI:
        argv.extend(["--firefox-adblock", FIREFOX_ADBLOCK_XPI])

    node_name = _str(options.get("node_name"))
    if node_name:
        argv.extend(["--node-name", node_name])

    for group in _str_list(options.get("node_groups")):
        argv.extend(["--node-group", group])

    public_url = _str(options.get("public_url"))
    if public_url:
        argv.extend(["--public-url", public_url])

    share_url = _str(options.get("share_url"))
    if share_url:
        argv.extend(["--share-url", share_url])

    allowed_hosts: list[str] = []
    for host in (auto_allowed_hosts or []) + _str_list(options.get("allowed_hosts")):
        if host not in allowed_hosts:
            allowed_hosts.append(host)
    for host in allowed_hosts:
        argv.extend(["--allowed-host", host])

    cluster_secret = _str(options.get("cluster_secret"))
    if cluster_secret:
        secret_path = _write_secret(secrets_dir, "cluster-secret", cluster_secret)
        argv.extend(["--cluster-secret-file", str(secret_path)])

    for peer in _str_list(options.get("peers")):
        argv.extend(["--peer", peer])

    # Browser & session settings
    browser = options.get("browser") or {}
    if not isinstance(browser, dict):
        browser = {}

    max_sessions = int(browser.get("max_sessions", 4))
    argv.extend(["--max-sessions", str(max_sessions)])
    argv.extend(["--default-width", str(int(browser.get("default_width", 1600)))])
    argv.extend(["--default-height", str(int(browser.get("default_height", 1000)))])
    argv.extend(["--idle-timeout-minutes", str(int(browser.get("idle_timeout_minutes", 30)))])

    max_mem = int(browser.get("max_session_memory_mb", 0))
    if max_mem > 0:
        argv.extend(["--max-session-memory-mb", str(max_mem)])

    display_mode = _str(browser.get("display_mode")) or "per-session"
    if display_mode not in ("per-session", "shared"):
        raise ConfigError(f"Unsupported browser.display_mode: {display_mode!r}")
    argv.extend(["--display-mode", display_mode])
    if display_mode == "shared" and shared_display:
        argv.extend(["--display", shared_display])

    video_encoder = _str(browser.get("video_encoder")) or "none"
    if video_encoder not in ("none", "x264"):
        raise ConfigError(f"Unsupported browser.video_encoder: {video_encoder!r}")
    if video_encoder == "x264":
        if display_mode != "per-session":
            raise ConfigError("browser.video_encoder 'x264' requires browser.display_mode 'per-session'")
        argv.extend(["--video-encoder", "x264"])

    adblock_default = bool(browser.get("adblock_default", True))
    argv.extend(["--adblock-default", "true" if adblock_default else "false"])

    human_input_default = bool(browser.get("human_input_default", False))
    argv.extend(["--human-input-default", "true" if human_input_default else "false"])

    # Recordings
    recordings = options.get("recordings") or {}
    if not isinstance(recordings, dict):
        recordings = {}
    rec_enabled = bool(recordings.get("enabled", True))
    argv.extend(["--record-sessions", "true" if rec_enabled else "false"])
    argv.extend(["--record-audio", "false"])
    argv.extend(["--recording-max-storage-mb", str(int(recordings.get("max_storage_mb", 2048)))])
    argv.extend(["--recording-max-age-hours", str(int(recordings.get("max_age_hours", 168)))])
    argv.extend(["--recording-max-count", str(int(recordings.get("max_count", 100)))])

    # SOCKS5 egress proxy
    socks = options.get("socks_proxy") or {}
    if not isinstance(socks, dict):
        socks = {}
    if bool(socks.get("enabled", False)):
        socks_port = int(socks.get("port", 1080))
        socks_allow = _str_list(socks.get("allow"))
        socks_user = _str(socks.get("username"))
        socks_pass = _str(socks.get("password"))
        if bool(socks_user) != bool(socks_pass):
            raise ConfigError("socks_proxy.username and socks_proxy.password must both be set or both empty")
        if not cluster_secret and not socks_allow and not (socks_user and socks_pass):
            raise ConfigError(
                "socks_proxy is enabled on 0.0.0.0 without protection: set cluster_secret, "
                "socks_proxy.allow CIDRs, or socks_proxy.username + socks_proxy.password"
            )
        argv.extend(["--socks-listen", f"0.0.0.0:{socks_port}"])
        socks_adv = _str(socks.get("advertise"))
        if socks_adv:
            argv.extend(["--socks-advertise", socks_adv])
        for cidr in socks_allow:
            argv.extend(["--socks-allow", cidr])
        if socks_user and socks_pass:
            creds_path = _write_secret(secrets_dir, "socks-credentials", f"{socks_user}:{socks_pass}\n")
            argv.extend(["--socks-credentials-file", str(creds_path)])

    # HTTP/SOCKS5 proxy for paired browser extensions and clients
    http_proxy = options.get("http_proxy") or {}
    if not isinstance(http_proxy, dict):
        http_proxy = {}
    if bool(http_proxy.get("enabled", False)):
        http_port = int(http_proxy.get("port", 3128))
        http_allow = _str_list(http_proxy.get("allow"))
        http_pass = _str(http_proxy.get("password"))
        if not cluster_secret and not http_pass:
            raise ConfigError(
                "http_proxy is enabled on 0.0.0.0 without authentication: set cluster_secret "
                "or http_proxy.password"
            )
        argv.extend(["--http-proxy-listen", f"0.0.0.0:{http_port}"])
        http_adv = _str(http_proxy.get("advertise"))
        if http_adv:
            argv.extend(["--http-proxy-advertise", http_adv])
        for cidr in http_allow:
            argv.extend(["--http-proxy-allow", cidr])
        if http_pass:
            pw_path = _write_secret(secrets_dir, "http-proxy-password", f"{http_pass}\n")
            argv.extend(["--http-proxy-password-file", str(pw_path)])

    # Upstream proxies list
    raw_proxies = options.get("upstream_proxies") or []
    if isinstance(raw_proxies, list) and raw_proxies:
        proxies_list: list[dict[str, str]] = []
        for idx, entry in enumerate(raw_proxies):
            if not isinstance(entry, dict):
                raise ConfigError(f"upstream_proxies[{idx}] must be an object")
            pid = _str(entry.get("id"))
            pname = _str(entry.get("name")) or pid
            purl = _str(entry.get("url"))
            if not pid or not purl:
                raise ConfigError(f"upstream_proxies[{idx}] requires non-empty 'id' and 'url'")
            proxies_list.append({"id": pid, "name": pname, "url": purl})
        proxies_path = _write_secret(
            secrets_dir,
            "proxies.json",
            json.dumps(proxies_list, indent=2) + "\n",
        )
        argv.extend(["--proxies-file", str(proxies_path)])

    # OpenID Connect
    oidc = options.get("oidc") or {}
    if not isinstance(oidc, dict):
        oidc = {}
    if bool(oidc.get("enabled", False)):
        issuer_url = _str(oidc.get("issuer_url"))
        client_id = _str(oidc.get("client_id"))
        client_secret = _str(oidc.get("client_secret"))
        if not cluster_secret:
            raise ConfigError("oidc.enabled requires cluster_secret to be set")
        if not issuer_url or not client_id or not client_secret:
            raise ConfigError("oidc.enabled requires oidc.issuer_url, oidc.client_id, and oidc.client_secret")
        oidc_secret_path = _write_secret(secrets_dir, "oidc-client-secret", f"{client_secret}\n")
        argv.extend([
            "--oidc-issuer-url",
            issuer_url,
            "--oidc-client-id",
            client_id,
            "--oidc-client-secret-file",
            str(oidc_secret_path),
        ])
        for group in _str_list(oidc.get("allowed_groups")):
            argv.extend(["--oidc-allowed-group", group])

    log_level = _str(options.get("log_level")) or "info"
    if log_level not in ("trace", "debug", "info", "warn", "error"):
        log_level = "info"
    env = {"RUST_LOG": f"browser_daemon={log_level},tower_http={log_level}"}

    return argv, env


def _start_shared_xvfb(width: int, height: int) -> str:
    display = ":99"
    subprocess.Popen(
        [XVFB_BIN, display, "-screen", "0", f"{width}x{height}x24", "-nolisten", "tcp"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    # Wait briefly for the X socket to appear.
    sock = Path("/tmp/.X11-unix/X99")
    for _ in range(30):
        if sock.exists():
            break
        time.sleep(0.1)
    return display


def main() -> int:
    try:
        options = json.loads(OPTIONS_PATH.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"ERROR: failed to read {OPTIONS_PATH}: {exc}", file=sys.stderr)
        return 1

    browser = options.get("browser") if isinstance(options.get("browser"), dict) else {}
    display_mode = _str(browser.get("display_mode")) or "per-session"
    shared_display = None
    if display_mode == "shared" and int(browser.get("max_sessions", 4)) > 0:
        width = int(browser.get("default_width", 1600))
        height = int(browser.get("default_height", 1000))
        shared_display = _start_shared_xvfb(width, height)

    auto_hosts = discover_ha_allowed_hosts()
    try:
        argv, env_overrides = build_command(
            options,
            auto_allowed_hosts=auto_hosts,
            shared_display=shared_display,
        )
    except ConfigError as exc:
        print(f"ERROR: invalid app configuration: {exc}", file=sys.stderr)
        return 1

    env = os.environ.copy()
    env.update(env_overrides)
    print(f"Starting browser-daemon (allowed hosts auto-discovered: {', '.join(auto_hosts) or 'none'})", flush=True)
    os.execve(BROWSER_DAEMON_BIN, argv, env)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
