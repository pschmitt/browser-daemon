"""DataUpdateCoordinator for Browser Daemon."""

from __future__ import annotations

import asyncio
import logging
from datetime import timedelta
from typing import Any

from homeassistant.config_entries import ConfigEntry
from homeassistant.core import HomeAssistant, callback
from homeassistant.exceptions import ConfigEntryAuthFailed
from homeassistant.helpers.update_coordinator import DataUpdateCoordinator, UpdateFailed

from .api import (
    BrowserDaemonAuthError,
    BrowserDaemonClient,
    BrowserDaemonConnectionError,
    BrowserDaemonUnsupportedError,
)
from .const import (
    CONF_POLL_INTERVAL,
    DEFAULT_POLL_INTERVAL,
    EVENT_SESSION_STARTED,
    EVENT_SESSION_STOPPED,
)

_LOGGER = logging.getLogger(__name__)


class BrowserDaemonCoordinator(DataUpdateCoordinator[dict[str, Any]]):
    """Manage fetching Browser Daemon mesh data."""

    def __init__(
        self,
        hass: HomeAssistant,
        entry: ConfigEntry,
        client: BrowserDaemonClient,
    ) -> None:
        """Initialize the coordinator."""
        self.entry = entry
        self.client = client
        poll_interval = entry.options.get(
            CONF_POLL_INTERVAL,
            entry.data.get(CONF_POLL_INTERVAL, DEFAULT_POLL_INTERVAL),
        )
        super().__init__(
            hass,
            _LOGGER,
            config_entry=entry,
            name=f"Browser Daemon ({entry.title})",
            update_interval=timedelta(seconds=poll_interval),
        )

        # None until the first refresh, which only sets the baseline.
        self._previous_sessions: dict[str, dict[str, Any]] | None = None
        # Nodes (by name and URL) that have not reported since the first refresh:
        # what they list first was there before.
        self._unseen_nodes: set[str] = set()

    async def _async_update_data(self) -> dict[str, Any]:
        """Fetch latest overview data from browser-daemon."""
        try:
            overview = await self.client.async_get_overview()
        except BrowserDaemonAuthError as err:
            # Asks the user for the cluster secret.
            raise ConfigEntryAuthFailed(
                f"Authentication failed with browser-daemon: {err}"
            ) from err
        except BrowserDaemonConnectionError as err:
            raise UpdateFailed(
                f"Connection error reaching browser-daemon: {err}"
            ) from err
        except Exception as err:
            raise UpdateFailed(
                f"Unexpected error fetching browser-daemon overview: {err}"
            ) from err

        # Process and normalize mesh nodes
        local_node = overview.get("local_node") or {}
        local_name = local_node.get("name") or "local"
        peers = overview.get("peers") or []

        all_nodes: dict[str, dict[str, Any]] = {
            local_name: {
                **local_node,
                "is_local": True,
                "status": "online",
                "latency_ms": 0,
            }
        }
        for peer in peers:
            p_name = peer.get("name")
            if p_name:
                all_nodes[p_name] = {
                    **peer,
                    "is_local": False,
                }

        # Extension-backed browsers are not mesh nodes; failures here must not
        # take the rest of the data down (older daemons lack the endpoint).
        browsers: dict[str, dict[str, Any]] = {}
        try:
            for browser in await self.client.async_list_extension_browsers():
                browsers[str(browser["id"])] = {
                    **browser,
                    "tab_count": len(browser.get("tabs") or []),
                }
        except Exception as err:  # noqa: BLE001
            _LOGGER.debug("Could not list extension browsers: %s", err)

        # Process sessions
        sessions = overview.get("sessions") or []
        sessions_by_id = {s["id"]: s for s in sessions if "id" in s}

        self._fire_session_events(sessions_by_id, peers, local_name)

        # Process profiles
        profiles = overview.get("profiles") or []
        profiles_by_name = {p["name"]: p for p in profiles if "name" in p}

        return {
            "overview": overview,
            "local_node": local_node,
            "peers": peers,
            "nodes": all_nodes,
            "browsers": browsers,
            "sessions": sessions,
            "sessions_by_id": sessions_by_id,
            "profiles": profiles,
            "profiles_by_name": profiles_by_name,
            "recordings": overview.get("recordings") or [],
            "total_sessions": overview.get("total_sessions", len(sessions)),
            "total_nodes": overview.get("total_nodes", len(all_nodes)),
            "online_nodes": overview.get(
                "online_nodes",
                len([n for n in all_nodes.values() if n.get("status") == "online"]),
            ),
            "total_profiles": overview.get("total_profiles", len(profiles)),
            "total_recordings": overview.get("total_recordings", 0),
            "total_storage_bytes": overview.get("total_storage_bytes", 0),
            "max_storage_bytes": overview.get("max_storage_bytes", 0),
        }

    def _fire_session_events(
        self,
        sessions: dict[str, dict[str, Any]],
        peers: list[dict[str, Any]],
        local_name: str,
    ) -> None:
        """Fire events for the sessions that started or stopped since the last refresh.

        A node that did not report its sessions says nothing about them: those known
        there are kept, without an event, until it does.
        """
        silent = {
            key
            for peer in peers
            if peer.get("status") != "online" or peer.get("sessions_stale")
            for key in (peer.get("name"), peer.get("url"))
            if key
        }

        def is_on(session: dict[str, Any], nodes: set[str]) -> bool:
            return session.get("node_name") in nodes or session.get("node_url") in nodes

        def fire(event: str, sid: str, session: dict[str, Any]) -> None:
            _LOGGER.debug("%s: %s (%s)", event, session.get("name"), sid)
            self.hass.bus.async_fire(
                event,
                {
                    "session_id": sid,
                    "name": session.get("name"),
                    "profile": session.get("profile"),
                    "engine": session.get("engine"),
                    "node": session.get("node_name") or local_name,
                },
            )

        previous = self._previous_sessions
        if previous is None:
            self._previous_sessions = dict(sessions)
            self._unseen_nodes = silent
            return

        for sid, session in sessions.items():
            if sid not in previous and not is_on(session, self._unseen_nodes):
                fire(EVENT_SESSION_STARTED, sid, session)

        kept: dict[str, dict[str, Any]] = {}
        for sid, session in previous.items():
            if sid in sessions:
                continue
            if is_on(session, silent):
                kept[sid] = session
            else:
                fire(EVENT_SESSION_STOPPED, sid, session)

        self._previous_sessions = {**kept, **sessions}
        self._unseen_nodes &= silent

    def get_active_session_for_profile(
        self, profile_name: str
    ) -> dict[str, Any] | None:
        """Find an active browser session for the specified profile."""
        if not self.data:
            return None
        sessions = self.data.get("sessions") or []
        for session in sessions:
            if session.get("profile") == profile_name:
                return session
        return None

    def get_online_nodes(self) -> list[str]:
        """Return a list of online node names."""
        if not self.data:
            return []
        nodes = self.data.get("nodes") or {}
        return [name for name, info in nodes.items() if info.get("status") == "online"]

    def is_node_online(self, node_name: str) -> bool:
        """Check if a specific node is currently online."""
        if not self.data:
            return False
        nodes = self.data.get("nodes") or {}
        node = nodes.get(node_name)
        return node is not None and node.get("status") == "online"

    async def async_watch_signals(self) -> None:
        """Keep the browsers' signals current from the daemon's push stream.

        Runs for the config entry's lifetime; reconnects with a backoff. Older
        daemons have no stream: their signals arrive with each poll instead.
        """
        delay = 5
        while True:
            try:
                async for event, data in self.client.async_stream_signals():
                    delay = 5
                    if event == "resync":
                        await self.async_request_refresh()
                    elif event == "signals":
                        self._apply_signals(data)
            except BrowserDaemonUnsupportedError:
                _LOGGER.info(
                    "This browser-daemon has no signals stream; signals update with each poll"
                )
                return
            except asyncio.CancelledError:
                raise
            except Exception as err:  # noqa: BLE001
                _LOGGER.debug("Signals stream ended: %s", err)
            await asyncio.sleep(delay)
            delay = min(delay * 2, 300)

    @callback
    def _apply_signals(self, data: dict[str, Any]) -> None:
        """Merge one pushed signals update into the coordinator's data."""
        browser_id = str(data.get("browser") or "")
        if not browser_id or not self.data:
            return
        browsers = dict(self.data.get("browsers") or {})
        current = browsers.get(browser_id)
        if current is None:
            # A browser this coordinator has not listed yet: fetch everything.
            if data.get("online"):
                self.hass.async_create_task(self.async_request_refresh())
            return
        updated = {**current, "signals": data.get("signals") or {}}
        if not data.get("online"):
            updated["online"] = False
        if updated == current:
            return
        browsers[browser_id] = updated
        self.async_set_updated_data({**self.data, "browsers": browsers})
