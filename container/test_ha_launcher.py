"""Unit tests for the Home Assistant app launcher."""

from __future__ import annotations

import json
from pathlib import Path
import stat
import tempfile
import unittest

import ha_launcher


class HaLauncherTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        self.data_dir = self.root / "data"
        self.secrets_dir = self.root / "secrets"

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_defaults_build_regular_node(self) -> None:
        argv, env = ha_launcher.build_command(
            {},
            data_dir=self.data_dir,
            secrets_dir=self.secrets_dir,
            auto_allowed_hosts=["homeassistant.local", "10.5.1.1"],
        )
        self.assertEqual(argv[:4], ["/usr/bin/browser-daemon", "run", "--bind", "0.0.0.0:3001"])
        self.assertIn("--display-mode", argv)
        self.assertEqual(argv[argv.index("--display-mode") + 1], "per-session")
        self.assertEqual(argv[argv.index("--max-sessions") + 1], "4")
        self.assertIn("homeassistant.local", argv)
        self.assertIn("10.5.1.1", argv)
        self.assertEqual(env["RUST_LOG"], "browser_daemon=info,tower_http=info")

    def test_proxy_only_node_with_socks_and_http_proxy(self) -> None:
        opts = {
            "node_name": "ha-exit",
            "node_groups": ["home", "residential"],
            "cluster_secret": "super-secret-value",
            "peers": ["https://browser.example.org"],
            "browser": {"max_sessions": 0},
            "socks_proxy": {
                "enabled": True,
                "port": 1080,
                "advertise": "10.5.1.1",
                "allow": ["10.0.0.0/8"],
                "username": "proxyuser",
                "password": "proxypass",
            },
            "http_proxy": {
                "enabled": True,
                "port": 3128,
                "advertise": "10.5.1.1",
                "allow": ["10.0.0.0/8"],
                "password": "",
            },
            "upstream_proxies": [
                {"id": "vpn", "name": "VPN Exit", "url": "socks5://10.0.0.2:1080"},
            ],
            "log_level": "debug",
        }
        argv, env = ha_launcher.build_command(
            opts,
            data_dir=self.data_dir,
            secrets_dir=self.secrets_dir,
        )
        self.assertEqual(argv[argv.index("--max-sessions") + 1], "0")
        self.assertEqual(argv[argv.index("--node-name") + 1], "ha-exit")
        self.assertEqual(argv[argv.index("--socks-listen") + 1], "0.0.0.0:1080")
        self.assertEqual(argv[argv.index("--socks-advertise") + 1], "10.5.1.1")
        self.assertEqual(argv[argv.index("--http-proxy-listen") + 1], "0.0.0.0:3128")
        # Secrets must be written to 0600 files, never placed directly in argv.
        self.assertNotIn("super-secret-value", argv)
        self.assertNotIn("proxypass", argv)
        secret_file = Path(argv[argv.index("--cluster-secret-file") + 1])
        self.assertEqual(secret_file.read_text(encoding="utf-8"), "super-secret-value")
        self.assertEqual(stat.S_IMODE(secret_file.stat().st_mode), 0o600)

        creds_file = Path(argv[argv.index("--socks-credentials-file") + 1])
        self.assertEqual(creds_file.read_text(encoding="utf-8"), "proxyuser:proxypass\n")
        self.assertEqual(stat.S_IMODE(creds_file.stat().st_mode), 0o600)

        proxies_file = Path(argv[argv.index("--proxies-file") + 1])
        parsed = json.loads(proxies_file.read_text(encoding="utf-8"))
        self.assertEqual(parsed, [{"id": "vpn", "name": "VPN Exit", "url": "socks5://10.0.0.2:1080"}])
        self.assertEqual(env["RUST_LOG"], "browser_daemon=debug,tower_http=debug")

    def test_unprotected_socks_proxy_rejected(self) -> None:
        with self.assertRaises(ha_launcher.ConfigError):
            ha_launcher.build_command(
                {"socks_proxy": {"enabled": True, "port": 1080}},
                data_dir=self.data_dir,
                secrets_dir=self.secrets_dir,
            )

    def test_unprotected_http_proxy_rejected(self) -> None:
        with self.assertRaises(ha_launcher.ConfigError):
            ha_launcher.build_command(
                {"http_proxy": {"enabled": True, "port": 3128}},
                data_dir=self.data_dir,
                secrets_dir=self.secrets_dir,
            )

    def test_x264_requires_per_session_display_mode(self) -> None:
        with self.assertRaises(ha_launcher.ConfigError):
            ha_launcher.build_command(
                {"browser": {"display_mode": "shared", "video_encoder": "x264"}},
                data_dir=self.data_dir,
                secrets_dir=self.secrets_dir,
            )

    def test_oidc_requires_cluster_secret(self) -> None:
        with self.assertRaises(ha_launcher.ConfigError):
            ha_launcher.build_command(
                {
                    "oidc": {
                        "enabled": True,
                        "issuer_url": "https://id.example.org/oauth2/openid/bd",
                        "client_id": "bd",
                        "client_secret": "shh",
                    }
                },
                data_dir=self.data_dir,
                secrets_dir=self.secrets_dir,
            )


if __name__ == "__main__":
    unittest.main()
