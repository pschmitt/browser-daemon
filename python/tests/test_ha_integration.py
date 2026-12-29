"""Focused contract tests for the optional Home Assistant integration."""

from __future__ import annotations

import importlib
import importlib.util
import json
import sys
from pathlib import Path
from types import ModuleType, SimpleNamespace
from typing import Any

import pytest

ROOT = Path(__file__).resolve().parents[2]
INTEGRATION = ROOT / "custom_components" / "browser_daemon"


class Marker:
    def __init__(self, key: str, group: str | None = None, **options: Any) -> None:
        self.key = key
        self.group = group
        self.options = options


class Schema:
    def __init__(self, fields: dict[Any, Any]) -> None:
        self.fields = fields

    def __call__(self, value: dict[str, Any]) -> dict[str, Any]:
        return value


def _install_home_assistant_stubs() -> None:
    """Provide only the HA contracts needed to import and exercise the platforms."""
    ha = ModuleType("homeassistant")
    ha.__path__ = []
    sys.modules["homeassistant"] = ha

    core = ModuleType("homeassistant.core")
    core.HomeAssistant = type("HomeAssistant", (), {})
    core.ServiceCall = type("ServiceCall", (), {})
    core.SupportsResponse = SimpleNamespace(OPTIONAL="optional")
    sys.modules["homeassistant.core"] = core

    exceptions = ModuleType("homeassistant.exceptions")
    exceptions.HomeAssistantError = type("HomeAssistantError", (Exception,), {})
    exceptions.ConfigEntryAuthFailed = type(
        "ConfigEntryAuthFailed", (exceptions.HomeAssistantError,), {}
    )
    sys.modules["homeassistant.exceptions"] = exceptions

    helpers = ModuleType("homeassistant.helpers")
    helpers.__path__ = []
    sys.modules["homeassistant.helpers"] = helpers

    validation = ModuleType("homeassistant.helpers.config_validation")
    validation.string = str
    validation.boolean = bool
    validation.positive_int = int
    validation.ensure_list = lambda value: value if isinstance(value, list) else [value]
    validation.ensure_list_csv = validation.ensure_list
    sys.modules["homeassistant.helpers.config_validation"] = validation

    entity_platform = ModuleType("homeassistant.helpers.entity_platform")
    entity_platform.AddEntitiesCallback = Any
    sys.modules["homeassistant.helpers.entity_platform"] = entity_platform

    config_entries = ModuleType("homeassistant.config_entries")
    config_entries.ConfigEntry = type("ConfigEntry", (), {})
    sys.modules["homeassistant.config_entries"] = config_entries

    const = ModuleType("homeassistant.const")
    const.Platform = SimpleNamespace(
        SENSOR="sensor", BINARY_SENSOR="binary_sensor", BUTTON="button", IMAGE="image"
    )
    const.EntityCategory = SimpleNamespace(DIAGNOSTIC="diagnostic")
    const.UnitOfInformation = SimpleNamespace(BYTES="B")
    const.UnitOfTime = SimpleNamespace(SECONDS="s")
    sys.modules["homeassistant.const"] = const

    class EntityDescription:
        def __init__(self, **kwargs: Any) -> None:
            self.__dict__.update(kwargs)

    sensor = ModuleType("homeassistant.components.sensor")
    sensor.SensorDeviceClass = SimpleNamespace(DATA_SIZE="data_size", DURATION="duration")
    sensor.SensorEntity = type("SensorEntity", (), {})
    sensor.SensorEntityDescription = EntityDescription
    sensor.SensorStateClass = SimpleNamespace(MEASUREMENT="measurement", TOTAL="total")
    sys.modules["homeassistant.components"] = ModuleType("homeassistant.components")
    sys.modules["homeassistant.components"].__path__ = []
    sys.modules["homeassistant.components.sensor"] = sensor

    binary_sensor = ModuleType("homeassistant.components.binary_sensor")
    binary_sensor.BinarySensorDeviceClass = SimpleNamespace(
        CONNECTIVITY="connectivity", RUNNING="running"
    )
    binary_sensor.BinarySensorEntity = type("BinarySensorEntity", (), {})
    binary_sensor.BinarySensorEntityDescription = EntityDescription
    sys.modules["homeassistant.components.binary_sensor"] = binary_sensor

    voluptuous = ModuleType("voluptuous")
    voluptuous.Schema = Schema
    voluptuous.Required = lambda key: Marker(key)
    voluptuous.Optional = lambda key, **kwargs: Marker(key, **kwargs)
    voluptuous.Exclusive = lambda key, group: Marker(key, group)
    voluptuous.In = lambda values: values
    voluptuous.All = lambda *values: values
    voluptuous.Range = lambda **kwargs: SimpleNamespace(**kwargs)
    voluptuous.Coerce = lambda kind: kind
    sys.modules["voluptuous"] = voluptuous

    package = ModuleType("custom_components")
    package.__path__ = [str(ROOT / "custom_components")]
    sys.modules["custom_components"] = package
    integration = ModuleType("custom_components.browser_daemon")
    integration.__path__ = [str(INTEGRATION)]
    sys.modules["custom_components.browser_daemon"] = integration

    api = ModuleType("custom_components.browser_daemon.api")
    api.BrowserDaemonError = Exception
    sys.modules[api.__name__] = api

    coordinator = ModuleType("custom_components.browser_daemon.coordinator")
    coordinator.BrowserDaemonCoordinator = type("BrowserDaemonCoordinator", (), {})
    sys.modules[coordinator.__name__] = coordinator

    entity = ModuleType("custom_components.browser_daemon.entity")

    class MeshEntity:
        def __init__(self, coordinator: Any, key: str) -> None:
            self.coordinator = coordinator
            self._key = key

    class NodeEntity(MeshEntity):
        def __init__(self, coordinator: Any, node_name: str, key: str) -> None:
            super().__init__(coordinator, key)
            self._node_name = node_name

    class BrowserEntity(MeshEntity):
        def __init__(self, coordinator: Any, browser_id: str, key: str) -> None:
            super().__init__(coordinator, key)
            self._browser_id = browser_id

    entity.BrowserDaemonEntity = MeshEntity
    entity.BrowserDaemonBrowserEntity = BrowserEntity
    entity.BrowserDaemonNodeEntity = NodeEntity
    sys.modules[entity.__name__] = entity


_install_home_assistant_stubs()
services = importlib.import_module("custom_components.browser_daemon.services")
sensor_platform = importlib.import_module("custom_components.browser_daemon.sensor")
binary_sensor_platform = importlib.import_module("custom_components.browser_daemon.binary_sensor")
constants = importlib.import_module("custom_components.browser_daemon.const")
api_spec = importlib.util.spec_from_file_location("ha_browser_daemon_api", INTEGRATION / "api.py")
api = importlib.util.module_from_spec(api_spec)
assert api_spec.loader is not None
api_spec.loader.exec_module(api)


class FakeClient:
    def __init__(self) -> None:
        self.calls: list[tuple[str, dict[str, Any]]] = []

    async def async_set_idle_timeout(self, **kwargs: Any) -> dict[str, Any]:
        self.calls.append(("set_idle_timeout", kwargs))
        return {"success": True, "idle_timeout_minutes": kwargs["minutes"]}

    async def async_open_tab(self, **kwargs: Any) -> dict[str, Any]:
        self.calls.append(("open_tab", kwargs))
        return {"id": "tab"}

    async def async_login(self, **kwargs: Any) -> dict[str, Any]:
        self.calls.append(("login", kwargs))
        return {"outcome": "needs_totp"}


class FakeCoordinator(
    sys.modules["custom_components.browser_daemon.coordinator"].BrowserDaemonCoordinator
):
    def __init__(self, data: dict[str, Any] | None = None) -> None:
        self.data = data or {"nodes": {}}
        self.client = FakeClient()
        self.listeners: list[Any] = []

    def async_add_listener(self, listener: Any) -> Any:
        self.listeners.append(listener)

        def remove() -> None:
            self.listeners.remove(listener)

        return remove


class FakeServices:
    def __init__(self) -> None:
        self.registered: dict[str, dict[str, Any]] = {}

    def async_register(self, domain: str, name: str, handler: Any, **kwargs: Any) -> None:
        self.registered[name] = {"handler": handler, **kwargs}

    def async_remove(self, domain: str, name: str) -> None:
        self.registered.pop(name, None)


class FakeResponse:
    def __init__(
        self,
        status: int,
        body: dict[str, Any] | None = None,
        *,
        content_type: str = "application/json",
    ) -> None:
        self.status = status
        self.body = body
        self.content_type = content_type
        self.content_length = 0 if body is None else 1

    async def read(self) -> bytes:
        return b""

    async def json(self) -> dict[str, Any]:
        if self.body is None:
            raise ValueError("response has no JSON body")
        return self.body

    async def text(self) -> str:
        return ""


class FakeHttpSession:
    def __init__(self, response: FakeResponse) -> None:
        self.response = response
        self.requests: list[dict[str, Any]] = []

    async def request(self, method: str, url: str, **kwargs: Any) -> FakeResponse:
        self.requests.append({"method": method, "url": url, **kwargs})
        return self.response


@pytest.fixture
def service_context():
    coordinator = FakeCoordinator()
    hass = SimpleNamespace(data={constants.DOMAIN: {"entry": coordinator}}, services=FakeServices())
    return hass, coordinator


@pytest.mark.asyncio
async def test_idle_timeout_service_accepts_zero_and_open_tab_targets_session(service_context):
    hass, coordinator = service_context
    await services.async_setup_services(hass)

    idle_schema = hass.services.registered[constants.SERVICE_SET_IDLE_TIMEOUT]["schema"]
    assert any(
        marker.key == constants.ATTR_IDLE_TIMEOUT
        and any(getattr(rule, "min", None) == 0 for rule in rules)
        for marker, rules in idle_schema.fields.items()
        if isinstance(marker, Marker)
    )

    result = await hass.services.registered[constants.SERVICE_SET_IDLE_TIMEOUT]["handler"](
        SimpleNamespace(
            data={
                "entry_id": "entry",
                constants.ATTR_SESSION_ID: "session",
                constants.ATTR_IDLE_TIMEOUT: 0,
            }
        )
    )
    assert result == {"success": True, "idle_timeout_minutes": 0}
    assert coordinator.client.calls[-1] == (
        "set_idle_timeout",
        {"session_id": "session", "minutes": 0, "node": None},
    )

    result = await hass.services.registered[constants.SERVICE_OPEN_TAB]["handler"](
        SimpleNamespace(
            data={"entry_id": "entry", "url": "https://example.test", "session_id": "session"}
        )
    )
    assert result == {"id": "tab"}
    assert coordinator.client.calls[-1] == (
        "open_tab",
        {"url": "https://example.test", "session_id": "session", "node": None},
    )


@pytest.mark.asyncio
async def test_login_service_returns_expected_interaction_state(service_context):
    hass, coordinator = service_context
    await services.async_setup_services(hass)
    login_schema = hass.services.registered[constants.SERVICE_LOGIN]["schema"]
    totp_fields = [
        marker for marker in login_schema.fields if isinstance(marker, Marker) and marker.group
    ]
    assert {marker.key for marker in totp_fields} == {"totp_secret", "totp_code"}
    assert {marker.group for marker in totp_fields} == {"totp"}
    call = SimpleNamespace(
        data={
            "entry_id": "entry",
            "session_id": "session",
            "tab": "tab",
            "username": "user",
            "password": "password-value",
            "totp_code": "123456",
            "success_selector": ".account-home",
        }
    )

    result = await hass.services.registered[constants.SERVICE_LOGIN]["handler"](call)

    assert result == {"outcome": "needs_totp"}
    assert coordinator.client.calls[-1] == (
        "login",
        {
            "session_id": "session",
            "tab": "tab",
            "username": "user",
            "password": "password-value",
            "totp_code": "123456",
            "success_selector": ".account-home",
            "timeout_seconds": 30,
        },
    )


@pytest.mark.asyncio
async def test_api_login_uses_cluster_secret_and_returns_needs_totp():
    http = FakeHttpSession(FakeResponse(200, {"outcome": "needs_totp"}))
    client = api.BrowserDaemonClient(http, "http://daemon.test", cluster_secret="cluster-secret")

    result = await client.async_login(
        "session",
        tab="tab",
        username="user",
        password="pass",
        totp_secret="seed",
        success_selector=".account-home",
    )

    assert result == {"outcome": "needs_totp"}
    request = http.requests[0]
    assert request["method"] == "POST"
    assert request["url"].endswith("/api/sessions/session/login")
    assert request["headers"]["X-Browser-Cluster-Secret"] == "cluster-secret"
    assert request["json"] == {
        "tab": "tab",
        "username": "user",
        "password": "pass",
        "totp_secret": "seed",
        "success_selector": ".account-home",
        "timeout_seconds": 30,
    }


@pytest.mark.asyncio
async def test_api_login_requires_cluster_secret():
    http = FakeHttpSession(FakeResponse(200, {"outcome": "authenticated"}))
    client = api.BrowserDaemonClient(http, "http://daemon.test")

    with pytest.raises(api.BrowserDaemonError, match="cluster secret"):
        await client.async_login("session", tab="tab", username="user", password="pass")

    assert http.requests == []


@pytest.mark.asyncio
async def test_idle_timeout_handles_204_without_json():
    http = FakeHttpSession(FakeResponse(204))
    client = api.BrowserDaemonClient(http, "http://daemon.test", cluster_secret="secret")

    result = await client.async_set_idle_timeout("session", 0)

    assert result == {
        "success": True,
        "session_id": "session",
        "idle_timeout_minutes": 0,
    }


@pytest.mark.asyncio
@pytest.mark.parametrize("platform", [sensor_platform, binary_sensor_platform])
async def test_new_nodes_are_added_once_and_listener_is_removed(platform):
    coordinator = FakeCoordinator({"nodes": {"initial": {}}})
    hass = SimpleNamespace(data={constants.DOMAIN: {"entry": coordinator}})
    unload_callbacks: list[Any] = []
    entry = SimpleNamespace(entry_id="entry", async_on_unload=unload_callbacks.append)
    batches: list[list[Any]] = []

    await platform.async_setup_entry(hass, entry, batches.append)
    assert len(coordinator.listeners) == 1
    coordinator.data["nodes"]["new"] = {}
    coordinator.listeners[0]()
    new_batch = batches[-1]
    assert new_batch
    assert all(entity._node_name == "new" for entity in new_batch)

    coordinator.listeners[0]()
    assert len(batches) == 2
    unload_callbacks[0]()
    assert coordinator.listeners == []


def test_recording_and_storage_sensors_are_gauges():
    descriptions = {
        description.key: description for description in sensor_platform.MESH_SENSOR_DESCRIPTIONS
    }
    assert descriptions["total_recordings"].state_class == "measurement"
    assert descriptions["total_storage_bytes"].state_class == "measurement"
    node_descriptions = {
        description.key: description for description in sensor_platform.NODE_SENSOR_DESCRIPTIONS
    }
    assert node_descriptions["storage_used_bytes"].state_class == "measurement"


def test_counter_attributes_list_profiles_sessions_and_nodes():
    data = {
        "local_node": {"name": "a"},
        "nodes": {
            "a": {"status": "online", "version": "1", "storage_used_bytes": 5},
            "b": {"status": "offline", "node_name": "b"},
        },
        "profiles": [
            {"id": "p1", "name": "work", "engine": "chromium", "size_bytes": 1, "x": 1},
            {"id": "p2", "name": "home", "node_name": "b"},
        ],
        "sessions": [{"id": "s1", "name": "one", "tabs_count": 2, "profile": "work"}],
    }
    profiles = sensor_platform.mesh_attributes("total_profiles", data)["profiles"]
    assert [(p["name"], p["node"]) for p in profiles] == [("work", "a"), ("home", "b")]
    assert "x" not in profiles[0]
    sessions = sensor_platform.mesh_attributes("total_sessions", data)["sessions"]
    assert sessions == [{"id": "s1", "name": "one", "node": "a", "profile": "work", "tabs": 2}]
    online = sensor_platform.mesh_attributes("online_nodes", data)
    assert online == {"online": ["a"], "offline": ["b"]}
    per_node = sensor_platform.node_attributes("storage_used_bytes", "b", data)
    assert [p["name"] for p in per_node["profiles"]] == ["home"]


@pytest.fixture
def integration(monkeypatch):
    """The package's public API, on the real exceptions."""
    session = ModuleType("homeassistant.helpers.aiohttp_client")
    session.async_get_clientsession = lambda hass, verify_ssl=True: ("session", verify_ssl)
    monkeypatch.setitem(sys.modules, session.__name__, session)
    monkeypatch.setitem(sys.modules, "custom_components.browser_daemon.api", api)
    monkeypatch.setattr(
        sys.modules["homeassistant.helpers.config_validation"],
        "empty_config_schema",
        lambda domain: None,
        raising=False,
    )
    spec = importlib.util.spec_from_file_location(
        "custom_components.browser_daemon",
        INTEGRATION / "__init__.py",
        submodule_search_locations=[str(INTEGRATION)],
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _daemon_entries(*entries: SimpleNamespace) -> SimpleNamespace:
    return SimpleNamespace(
        config_entries=SimpleNamespace(async_entries=lambda domain: list(entries))
    )


def _daemon_entry(entry_id: str, url: str, secret: str | None, *, disabled_by=None):
    return SimpleNamespace(
        entry_id=entry_id,
        disabled_by=disabled_by,
        data={"url": url, "cluster_secret": secret, "verify_ssl": False},
    )


def test_get_daemon_builds_a_client_from_the_selected_entry(integration):
    from browser_daemon_client import BrowserDaemon

    hass = _daemon_entries(
        _daemon_entry("off", "http://off", "x", disabled_by="user"),
        _daemon_entry("a", "http://a/", " secret-a "),
        _daemon_entry("b", "http://b", None),
    )

    class Custom(BrowserDaemon):
        pass

    first = integration.async_get_daemon(hass, client="Test")
    assert (first.url, first.secret, first.client) == ("http://a", "secret-a", "Test")
    assert first.session == ("session", False)

    selected = integration.async_get_daemon(hass, client="Test", cls=Custom, entry_id="b")
    assert isinstance(selected, Custom)
    assert (selected.url, selected.secret) == ("http://b", None)


@pytest.mark.parametrize("entry_id", ["gone", "off"])
def test_get_daemon_never_falls_back_to_another_entry(integration, entry_id):
    hass = _daemon_entries(
        _daemon_entry("off", "http://off", "x", disabled_by="user"),
        _daemon_entry("a", "http://a", "s"),
    )
    with pytest.raises(integration.BrowserDaemonNotConfiguredError):
        integration.async_get_daemon(hass, client="Test", entry_id=entry_id)


def test_get_coordinator_never_falls_back_to_another_entry(integration):
    coordinator = integration.BrowserDaemonCoordinator()
    hass = SimpleNamespace(data={integration.DOMAIN: {"a": coordinator}})
    assert integration.async_get_coordinator(hass) is coordinator
    assert integration.async_get_coordinator(hass, "a") is coordinator
    assert integration.async_get_coordinator(hass, "gone") is None


@pytest.mark.asyncio
@pytest.mark.parametrize("phase", ["request", "read"])
async def test_api_timeouts_are_connection_errors(phase):
    response = FakeResponse(200, {})
    http = FakeHttpSession(response)

    async def time_out(*args: Any, **kwargs: Any) -> None:
        raise TimeoutError

    setattr(http if phase == "request" else response, phase, time_out)
    client = api.BrowserDaemonClient(http, "http://daemon.test", cluster_secret="secret")

    with pytest.raises(api.BrowserDaemonConnectionError, match="Timed out"):
        await client.async_get_overview()


@pytest.fixture
def session_events(monkeypatch):
    """Refreshes the real coordinator with an overview; returns the events it fired."""
    update = ModuleType("homeassistant.helpers.update_coordinator")

    class DataUpdateCoordinator:
        def __class_getitem__(cls, item: Any) -> type:
            return cls

        def __init__(self, hass: Any, *args: Any, **kwargs: Any) -> None:
            self.hass = hass

    update.DataUpdateCoordinator = DataUpdateCoordinator
    update.UpdateFailed = type("UpdateFailed", (Exception,), {})
    monkeypatch.setitem(sys.modules, update.__name__, update)
    monkeypatch.setattr(
        sys.modules["homeassistant.core"], "callback", lambda f: f, raising=False
    )
    monkeypatch.setitem(sys.modules, "custom_components.browser_daemon.api", api)
    name = "custom_components.browser_daemon.coordinator_under_test"
    spec = importlib.util.spec_from_file_location(name, INTEGRATION / "coordinator.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)

    fired: list[tuple[str, str]] = []
    hass = SimpleNamespace(
        bus=SimpleNamespace(
            async_fire=lambda event, data: fired.append(
                (event.removeprefix("browser_daemon_session_"), data["session_id"])
            )
        )
    )

    class Client:
        overview: dict[str, Any] = {}

        async def async_get_overview(self) -> dict[str, Any]:
            return self.overview

        async def async_list_extension_browsers(self) -> list[Any]:
            return []

    client = Client()
    entry = SimpleNamespace(options={}, data={}, title="test")
    coordinator = module.BrowserDaemonCoordinator(hass, entry, client)

    async def refresh(
        sessions: dict[str, str], **peers: dict[str, Any]
    ) -> list[tuple[str, str]]:
        """`sessions`: id to node; `peers`: name to its state."""
        client.overview = {
            "local_node": {"name": "local"},
            "peers": [
                {"name": peer, "url": f"http://{peer}", "status": "online", **state}
                for peer, state in peers.items()
            ],
            "sessions": [
                {"id": sid, "node_name": node, "node_url": f"http://{node}"}
                for sid, node in sessions.items()
            ],
        }
        fired.clear()
        await coordinator._async_update_data()
        return sorted(fired)

    refresh.coordinator, refresh.client = coordinator, client
    return refresh


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("error", "raised"),
    [
        (api.BrowserDaemonAuthError, "ConfigEntryAuthFailed"),
        (api.BrowserDaemonConnectionError, "UpdateFailed"),
        (api.BrowserDaemonError, "UpdateFailed"),
    ],
)
async def test_only_a_refusal_asks_for_new_credentials(session_events, error, raised):
    async def fail() -> dict[str, Any]:
        raise error("no")

    session_events.client.async_get_overview = fail
    with pytest.raises(Exception, match="no") as err:
        await session_events.coordinator._async_update_data()
    assert type(err.value).__name__ == raised


@pytest.mark.asyncio
async def test_session_events_follow_real_starts_and_stops(session_events):
    assert await session_events({"a": "local", "b": "peer"}, peer={}) == []
    assert await session_events({"a": "local", "c": "peer"}, peer={}) == [
        ("started", "c"),
        ("stopped", "b"),
    ]
    assert await session_events({}, peer={}) == [("stopped", "a"), ("stopped", "c")]
    # A node that joins later brings new sessions; one that leaves the mesh ends them.
    assert await session_events({"d": "new"}, peer={}, new={}) == [("started", "d")]
    assert await session_events({}, peer={}) == [("stopped", "d")]


@pytest.mark.asyncio
@pytest.mark.parametrize("silent", [{"status": "unreachable"}, {"sessions_stale": True}])
async def test_a_silent_node_fires_no_session_events(session_events, silent):
    await session_events({"a": "peer", "b": "peer", "c": "local"}, peer={})
    assert await session_events({"c": "local"}, peer=silent) == []
    # Others are still followed meanwhile.
    assert await session_events({}, peer=silent) == [("stopped", "c")]
    # Back: only what really ended meanwhile is reported.
    assert await session_events({"a": "peer"}, peer={}) == [("stopped", "b")]


@pytest.mark.asyncio
async def test_a_node_silent_at_startup_only_sets_its_baseline(session_events):
    assert await session_events({}, peer={"status": "unreachable"}) == []
    assert await session_events({"a": "peer"}, peer={}) == []
    assert await session_events({"a": "peer", "b": "peer"}, peer={}) == [("started", "b")]


@pytest.mark.asyncio
async def test_api_waits_long_for_browsers_and_storage():
    http = FakeHttpSession(FakeResponse(200, {}))
    client = api.BrowserDaemonClient(http, "http://daemon.test", cluster_secret="secret")
    await client.async_create_session()
    await client.async_delete_session("session")
    await client.async_clear_profile("work")
    await client.async_vacuum_recordings()
    assert [r["timeout"].total for r in http.requests] == [300, 300, 3600, 3600]


@pytest.mark.asyncio
async def test_an_unknown_entry_is_an_error_and_no_entry_takes_the_first(service_context):
    hass, coordinator = service_context
    await services.async_setup_services(hass)
    open_tab = hass.services.registered[constants.SERVICE_OPEN_TAB]["handler"]
    data = {"url": "https://example.test", "session_id": "session"}

    with pytest.raises(services.HomeAssistantError, match="gone"):
        await open_tab(SimpleNamespace(data={**data, "entry_id": "gone"}))
    assert coordinator.client.calls == []
    assert await open_tab(SimpleNamespace(data=data)) == {"id": "tab"}


@pytest.mark.asyncio
async def test_actions_survive_the_unload_of_the_last_entry(integration):
    async def unload_platforms(entry: Any, platforms: Any) -> bool:
        return True

    hass = SimpleNamespace(
        data={},
        services=FakeServices(),
        config_entries=SimpleNamespace(async_unload_platforms=unload_platforms),
    )
    await integration.async_setup(hass, {})
    registered = set(hass.services.registered)
    assert constants.SERVICE_RUN in registered
    hass.data[integration.DOMAIN]["entry"] = integration.BrowserDaemonCoordinator()

    assert await integration.async_unload_entry(hass, SimpleNamespace(entry_id="entry"))
    assert hass.data[integration.DOMAIN] == {}
    assert set(hass.services.registered) == registered


class FakePage:
    """The dashboard's page, which hands out a viewer's token."""

    def __init__(self, status: int | None) -> None:
        self.status = status
        self.cookies: dict[str, Any] = {}
        self.headers = SimpleNamespace(getall=lambda name, default: default)

    async def __aenter__(self) -> FakePage:
        if self.status is None:
            raise TimeoutError
        return self

    async def __aexit__(self, *args: Any) -> None:
        return None


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("page", "error"),
    [
        (None, api.BrowserDaemonConnectionError),
        (502, api.BrowserDaemonConnectionError),
        (200, api.BrowserDaemonAuthError),
    ],
)
async def test_a_token_that_could_not_be_fetched_is_no_refusal(page, error):
    http = FakeHttpSession(FakeResponse(401))
    http.get = lambda url, **kwargs: FakePage(page)
    client = api.BrowserDaemonClient(http, "http://daemon.test")
    with pytest.raises(error):
        await client.async_get_overview()


@pytest.fixture
def config_flow(monkeypatch):
    """The real config flow, on the few parts of Home Assistant it uses."""

    class Flow:
        def __init_subclass__(cls, **kwargs: Any) -> None:
            super().__init_subclass__()

        def async_show_form(self, **kwargs: Any) -> dict[str, Any]:
            return {"type": "form", **kwargs}

        def async_create_entry(self, **kwargs: Any) -> dict[str, Any]:
            return {"type": "create_entry", **kwargs}

        def async_update_reload_and_abort(self, entry: Any, *, data: Any) -> dict[str, Any]:
            entry.data = data
            return {"type": "abort"}

    class OptionsFlow(Flow):
        def __init__(self, entry: Any) -> None:
            self.config_entry = entry
            self.options = dict(entry.options)

    entries = sys.modules["homeassistant.config_entries"]
    monkeypatch.setattr(entries, "ConfigFlow", Flow, raising=False)
    monkeypatch.setattr(entries, "OptionsFlow", OptionsFlow, raising=False)
    monkeypatch.setattr(entries, "OptionsFlowWithConfigEntry", OptionsFlow, raising=False)
    monkeypatch.setattr(sys.modules["homeassistant"], "config_entries", entries, raising=False)
    monkeypatch.setattr(
        sys.modules["homeassistant.core"], "callback", lambda f: f, raising=False
    )
    result = ModuleType("homeassistant.data_entry_flow")
    result.FlowResult = dict
    monkeypatch.setitem(sys.modules, result.__name__, result)
    session = ModuleType("homeassistant.helpers.aiohttp_client")
    session.async_get_clientsession = lambda hass, verify_ssl=True: "session"
    monkeypatch.setitem(sys.modules, session.__name__, session)
    monkeypatch.setitem(sys.modules, "custom_components.browser_daemon.api", api)
    name = "custom_components.browser_daemon.config_flow_under_test"
    spec = importlib.util.spec_from_file_location(name, INTEGRATION / "config_flow.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


@pytest.mark.asyncio
async def test_reauth_replaces_only_the_secret(config_flow, monkeypatch):
    before = {
        "url": "http://daemon.test",
        "cluster_secret": "old",
        "verify_ssl": False,
        "poll_interval": 60,
    }
    entry = SimpleNamespace(data=dict(before))
    refusal: list[Exception] = [
        api.BrowserDaemonAuthError("no"),
        api.BrowserDaemonConnectionError("down"),
    ]
    tried: list[Any] = []

    async def overview(self: Any) -> dict[str, Any]:
        tried.append((self.base_url, self.cluster_secret, self.verify_ssl))
        if refusal:
            raise refusal.pop(0)
        return {}

    monkeypatch.setattr(api.BrowserDaemonClient, "async_get_overview", overview)
    flow = config_flow.BrowserDaemonConfigFlow()
    flow.hass = None
    flow._get_reauth_entry = lambda: entry

    form = await flow.async_step_reauth(entry.data)
    assert (form["step_id"], form["errors"]) == ("reauth_confirm", {})
    for error in ("invalid_auth", "cannot_connect"):
        form = await flow.async_step_reauth_confirm({"cluster_secret": "new"})
        assert form["errors"] == {"base": error}
        assert entry.data == before
    assert await flow.async_step_reauth_confirm({"cluster_secret": " new "}) == {"type": "abort"}
    assert entry.data == {**before, "cluster_secret": "new"}
    assert tried[-1] == ("http://daemon.test", "new", False)


@pytest.mark.parametrize("name", ["strings.json", "translations/en.json", "translations/de.json"])
def test_every_translation_has_the_reauth_step(name):
    config = json.loads((INTEGRATION / name).read_text(encoding="utf-8"))["config"]
    assert set(config["step"]["reauth_confirm"]) == {"title", "description", "data"}
    assert "{url}" in config["step"]["reauth_confirm"]["description"]
    assert config["abort"]["reauth_successful"]


def test_the_lists_behind_the_counters_are_not_recorded():
    data = {"local_node": {"name": "a"}, "nodes": {"a": {"storage_used_bytes": 1}}}
    given = {
        key
        for desc in sensor_platform.MESH_SENSOR_DESCRIPTIONS
        for key in sensor_platform.mesh_attributes(desc.key, data)
    } | {
        key
        for desc in sensor_platform.NODE_SENSOR_DESCRIPTIONS
        for key in sensor_platform.node_attributes(desc.key, "a", data)
    }
    for cls in (sensor_platform.BrowserDaemonMeshSensor, sensor_platform.BrowserDaemonNodeSensor):
        assert given <= cls._unrecorded_attributes


@pytest.mark.asyncio
async def test_actions_that_name_no_browser_use_the_entrys_defaults(service_context):
    hass, coordinator = service_context
    coordinator.entry = SimpleNamespace(
        options={"default_node": "far", "default_profile": "work"}
    )
    targets: list[Any] = []

    async def create(**kwargs: Any) -> dict[str, Any]:
        targets.append((kwargs["profile"], kwargs["node"]))
        return {}

    async def run(payload: dict[str, Any], *, node: str | None) -> dict[str, Any]:
        targets.append((payload.get("profile"), node))
        return {"ok": True}

    async def refresh() -> None:
        return None

    coordinator.client.async_create_session = create
    coordinator.client.async_run = run
    coordinator.async_request_refresh = refresh
    await services.async_setup_services(hass)
    for service, extra in (
        (constants.SERVICE_CREATE_SESSION, {}),
        (constants.SERVICE_RUN, {"script": "x"}),
    ):
        handler = hass.services.registered[service]["handler"]
        for data in ({}, {"profile": ""}, {"profile": "home"}, {"node": "near"}):
            await handler(SimpleNamespace(data={**extra, **data}))
    assert targets == [("work", "far"), (None, None), ("home", None), (None, "near")] * 2


@pytest.mark.asyncio
async def test_api_reaches_other_nodes_through_the_peer_route():
    http = FakeHttpSession(FakeResponse(200, {}))
    client = api.BrowserDaemonClient(http, "http://daemon.test", cluster_secret="secret")
    await client.async_create_session(node="far")
    await client.async_get_tabs(node="far")
    assert [r["url"] for r in http.requests] == [
        "http://daemon.test/api/peers/far/sessions",
        "http://daemon.test/api/peers/far/json/list",
    ]


@pytest.mark.asyncio
async def test_options_can_be_saved_without_a_default_profile(config_flow):
    coordinator = SimpleNamespace(data={"nodes": {"a": {}}, "profiles_by_name": {"work": {}}})
    entry = SimpleNamespace(entry_id="entry", data={}, options={"default_node": "gone"})
    flow = config_flow.BrowserDaemonOptionsFlowHandler(entry)
    flow.hass = SimpleNamespace(data={constants.DOMAIN: {"entry": coordinator}})

    form = await flow.async_step_init()
    fields = {marker.key: (marker, rule) for marker, rule in form["data_schema"].fields.items()}
    node, profile = fields["default_node"], fields["default_profile"]
    # A saved node that is offline stays a choice; nothing is filled in for the user.
    assert node[1] == ["a", "gone"]
    assert node[0].options == {"description": {"suggested_value": "gone"}}
    assert profile[1] == ["work"]
    assert profile[0].options == {"description": {"suggested_value": None}}
