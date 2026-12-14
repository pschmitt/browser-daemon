# The Home Assistant integration (custom_components/browser_daemon), for
# services.home-assistant.customComponents.
{
  lib,
  buildHomeAssistantComponent,
  browser-daemon-client,
}:
let
  manifest = lib.importJSON ../custom_components/browser_daemon/manifest.json;
in
buildHomeAssistantComponent {
  owner = "pschmitt";
  domain = "browser_daemon";
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = ../custom_components;
  };

  # The client is released with the daemon, so its version matches the pin.
  dependencies = [ browser-daemon-client ];

  meta = {
    description = "Home Assistant custom component: browser-daemon";
    homepage = "https://github.com/pschmitt/browser-daemon";
    license = lib.licenses.gpl3Only;
    platforms = lib.platforms.linux;
  };
}
