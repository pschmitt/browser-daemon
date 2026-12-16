{
  pkgs,
  browser-daemon,
  ublock-origin-lite,
  ublock-origin-xpi,
}:
let
  fontsConf = pkgs.makeFontsConf {
    fontDirectories = [
      pkgs.liberation_ttf
      pkgs.noto-fonts-color-emoji
    ];
  };

  chromiumWrapper = pkgs.writeShellScriptBin "chromium-wrapper" ''
    exec ${pkgs.chromium}/bin/chromium --no-sandbox "$@"
  '';

  haLauncher = pkgs.stdenvNoCC.mkDerivation {
    pname = "browser-daemon-ha-launcher";
    version = browser-daemon.version;
    src = ../container;
    dontBuild = true;
    installPhase = ''
      install -Dm755 ha_launcher.py "$out/lib/browser-daemon/ha_launcher.py"
    '';
  };

  entrypoint = pkgs.writeShellScriptBin "browser-daemon-entrypoint" ''
    set -eu

    if [ "$#" -gt 0 ]; then
      exec ${browser-daemon}/bin/browser-daemon "$@"
    fi

    if [ -f /data/options.json ]; then
      exec ${pkgs.python3}/bin/python3 ${haLauncher}/lib/browser-daemon/ha_launcher.py
    fi

    exec ${browser-daemon}/bin/browser-daemon run \
      --bind 0.0.0.0:3001 \
      --display-mode per-session \
      --chromium ${chromiumWrapper}/bin/chromium-wrapper \
      --firefox ${pkgs.firefox}/bin/firefox \
      --xvfb ${pkgs.xorg-server}/bin/Xvfb \
      --xdotool ${pkgs.xdotool}/bin/xdotool \
      --ffmpeg ${pkgs.ffmpeg}/bin/ffmpeg \
      --video-ffmpeg ${pkgs.ffmpeg}/bin/ffmpeg \
      --chromium-adblock ${ublock-origin-lite} \
      --firefox-adblock ${ublock-origin-xpi}/ublock-origin.xpi \
      --profile-dir /var/lib/browser-daemon/profiles \
      --recordings-dir /var/lib/browser-daemon/recordings
  '';
in
pkgs.dockerTools.buildLayeredImage {
  name = "ghcr.io/pschmitt/browser-daemon";
  tag = "latest";
  maxLayers = 120;

  contents = [
    browser-daemon
    chromiumWrapper
    entrypoint
    haLauncher
    pkgs.bashInteractive
    pkgs.cacert
    pkgs.chromium
    pkgs.coreutils
    pkgs.dockerTools.fakeNss
    pkgs.ffmpeg
    pkgs.firefox
    pkgs.fontconfig
    pkgs.liberation_ttf
    pkgs.noto-fonts-color-emoji
    pkgs.python3
    pkgs.tini
    pkgs.xdotool
    pkgs.xorg-server
  ];

  fakeRootCommands = ''
    mkdir -p \
      ./tmp \
      ./tmp/.X11-unix \
      ./var/lib/browser-daemon/profiles \
      ./var/lib/browser-daemon/recordings \
      ./run/browser-daemon \
      ./root
    chmod 1777 ./tmp ./tmp/.X11-unix
    chmod 0700 ./run/browser-daemon
  '';

  config = {
    Entrypoint = [
      "${pkgs.tini}/bin/tini"
      "--"
      "${entrypoint}/bin/browser-daemon-entrypoint"
    ];
    ExposedPorts = {
      "3001/tcp" = { };
      "1080/tcp" = { };
      "3128/tcp" = { };
    };
    Env = [
      "PATH=/bin"
      "HOME=/root"
      "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
      "FONTCONFIG_FILE=${fontsConf}"
      "BROWSER_DAEMON_BIN=${browser-daemon}/bin/browser-daemon"
      "BROWSER_DAEMON_CHROMIUM_BIN=${chromiumWrapper}/bin/chromium-wrapper"
      "BROWSER_DAEMON_FIREFOX_BIN=${pkgs.firefox}/bin/firefox"
      "BROWSER_DAEMON_XVFB_BIN=${pkgs.xorg-server}/bin/Xvfb"
      "BROWSER_DAEMON_XDOTOOL_BIN=${pkgs.xdotool}/bin/xdotool"
      "BROWSER_DAEMON_FFMPEG_BIN=${pkgs.ffmpeg}/bin/ffmpeg"
      "BROWSER_DAEMON_CHROMIUM_ADBLOCK=${ublock-origin-lite}"
      "BROWSER_DAEMON_FIREFOX_ADBLOCK=${ublock-origin-xpi}/ublock-origin.xpi"
    ];
    Labels = {
      "org.opencontainers.image.source" = "https://github.com/pschmitt/browser-daemon";
      "org.opencontainers.image.version" = browser-daemon.version;
      "org.opencontainers.image.licenses" = "GPL-3.0-only";
      "org.opencontainers.image.description" =
        "Remote Chromium & Firefox browser node, SOCKS5 egress, and HTTP proxy for a browser-daemon mesh";
    };
  };
}
