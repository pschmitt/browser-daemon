{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.browser-daemon;
  adblockPkgs = pkgs.callPackage ./adblock.nix { };
  # The screen is larger than any session window (up to 4K), and the X pointer is
  # parked in the margin outside all of them. Headful Chromium reports the real
  # pointer as a mouse move whenever it handles a mouse press; with the pointer
  # over a window that move cancels drags, so text could not be selected in handoff.
  screenWidth = lib.max cfg.defaultWidth 3840 + 16;
  screenHeight = lib.max cfg.defaultHeight 2160 + 16;
  pulseDir = "/run/browser-daemon-pulse";
  # A bare PulseAudio for the browsers: an idle default sink, and the daemon
  # adds a null sink per session through pactl.
  pulseConfig = pkgs.writeText "browser-daemon-pulse.pa" ''
    load-module module-native-protocol-unix socket=${pulseDir}/native auth-anonymous=1
    load-module module-null-sink sink_name=browserd_idle sink_properties=device.description=browser-daemon
    set-default-sink browserd_idle
  '';
  # StateDirectory is relative to /var/lib.
  stateDirectory =
    if lib.hasPrefix "/var/lib/" cfg.dataDir then lib.removePrefix "/var/lib/" cfg.dataDir else null;
  sa = cfg.secretAgent;
  runTokenCredential = name: "run-token-${builtins.hashString "sha256" name}";
  # What the run tokens may do; the tokens themselves are systemd credentials.
  runTokens = pkgs.writeText "browser-daemon-run-tokens.json" (
    builtins.toJSON (
      lib.mapAttrsToList (
        name: t:
        {
          inherit name;
          inherit (t)
            profiles
            scripts
            sites
            proxy
            ;
        }
        // (
          if t.tokenFile != null then
            { token_file = runTokenCredential name; }
          else
            { sha256 = lib.toLower t.sha256; }
        )
      ) cfg.run.tokens
    )
  );
  # rbw (and the phone unlock) use the rbw-agent in the user's runtime directory,
  # which a system service is not given.
  secretAgentStart = pkgs.writeShellScript "browser-daemon-secret-agent" ''
    export XDG_RUNTIME_DIR="/run/user/$(id -u)"
    exec ${lib.getExe cfg.package} secret-agent \
      --cluster-secret-file "$CREDENTIALS_DIRECTORY/cluster-secret" \
      --rbw ${lib.getExe' sa.rbwPackage "rbw"} \
      --unlock-host ${lib.escapeShellArg sa.unlockHost} \
      ${
        lib.escapeShellArgs (
          lib.concatMap (n: [
            "--node"
            n
          ]) sa.nodes
          ++ lib.optionals (sa.unlockWebhook != null) [
            "--unlock-webhook"
            sa.unlockWebhook
          ]
          ++ lib.optionals (sa.notifyWebhook != null) [
            "--notify-webhook"
            sa.notifyWebhook
          ]
          ++ lib.optionals (sa.rbwApi.url != null) [
            "--rbw-api-url"
            sa.rbwApi.url
          ]
        )
      } \
      ${lib.optionalString (sa.rbwApi.url != null) (
        lib.concatStringsSep " " (
          [ ''--rbw-api-ca "$CREDENTIALS_DIRECTORY/rbw-api-ca"'' ]
          ++ lib.imap0 (
            i: _:
            ''--rbw-api-cert "$CREDENTIALS_DIRECTORY/rbw-api-cert-${toString i}" --rbw-api-key "$CREDENTIALS_DIRECTORY/rbw-api-key-${toString i}"''
          ) sa.rbwApi.clients
        )
      )}
  '';
  parkPointer = pkgs.writeShellScript "browser-daemon-park-pointer" ''
    for _ in $(seq 50); do
      DISPLAY=${cfg.display} ${lib.getExe pkgs.xdotool} mousemove ${toString (screenWidth - 1)} ${toString (screenHeight - 1)} && exit 0
      sleep 0.1
    done
    exit 1
  '';
in
{
  options.services.browser-daemon = {
    enable = lib.mkEnableOption "native remote browser daemon";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.browser-daemon or (pkgs.callPackage ./package.nix { });
      defaultText = lib.literalExpression "pkgs.browser-daemon (the flake's package when the module comes from the flake)";
      description = "browser-daemon package to run.";
    };

    chromiumPackage = lib.mkOption {
      type = lib.types.package;
      default = pkgs.chromium;
      defaultText = lib.literalExpression "pkgs.chromium";
      description = "Chromium package to spawn for sessions.";
    };

    firefoxPackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = pkgs.firefox;
      defaultText = lib.literalExpression "pkgs.firefox";
      description = "Firefox package to spawn for sessions. Set to null to disable Firefox engine.";
    };

    displayMode = lib.mkOption {
      type = lib.types.enum [
        "shared"
        "per-session"
      ];
      default = "shared";
      description = ''
        Where browser windows live: one shared Xvfb (`display`), or an Xvfb per
        session, sized to its window, which video streaming needs (each session's
        screen can then be captured on its own).
      '';
    };

    video = {
      enable = lib.mkEnableOption "the handoff live view as H.264 video (needs displayMode = \"per-session\")";
      encoder = lib.mkOption {
        type = lib.types.enum [
          "vaapi"
          "x264"
        ];
        default = "x264";
        description = "H.264 encoder: VAAPI (GPU, needs a VAAPI driver, e.g. intel-media-driver) or x264 (CPU).";
      };
      vaapiDevice = lib.mkOption {
        type = lib.types.str;
        default = "/dev/dri/renderD128";
        description = "Render node for VAAPI encoding.";
      };
      ffmpegPackage = lib.mkOption {
        type = lib.types.package;
        default = pkgs.ffmpeg-full;
        defaultText = lib.literalExpression "pkgs.ffmpeg-full";
        description = "ffmpeg with x11grab (the default ffmpeg lacks it).";
      };
    };

    gpu.enable = lib.mkEnableOption ''
      rendering Chromium on the GPU (ANGLE on Vulkan, through the render node)
      instead of in software. Pages then see the real GPU in WebGL rather than
      a software renderer, which bot detectors flag. Needs a Vulkan driver
      (hardware.graphics)
    '';

    xvfbPackage = lib.mkOption {
      type = lib.types.package;
      default = pkgs.xorg-server;
      defaultText = lib.literalExpression "pkgs.xorg-server";
      description = "Xvfb server package.";
    };

    bind = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:3001";
      example = "127.0.0.1:3001";
      description = "Listen address and port (IP literal, `[::1]:3001` for IPv6) for the HTTP/WebSocket daemon.";
    };

    display = lib.mkOption {
      type = lib.types.str;
      default = ":98";
      description = "X11 virtual display to use.";
    };

    dataDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/browser-daemon";
      description = "State directory for browser profiles and runtime data.";
    };

    maxSessions = lib.mkOption {
      type = lib.types.ints.positive;
      default = 8;
      description = "Maximum number of concurrent browser processes.";
    };

    defaultWidth = lib.mkOption {
      type = lib.types.ints.positive;
      default = 1600;
      description = "Default window width in pixels.";
    };

    defaultHeight = lib.mkOption {
      type = lib.types.ints.positive;
      default = 1000;
      description = "Default window height in pixels.";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "browser-daemon";
      description = "User account under which browser-daemon runs.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "browser-daemon";
      description = "Group under which browser-daemon runs.";
    };

    nodeName = lib.mkOption {
      type = lib.types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      description = "Node identifier for peer-to-peer mesh.";
    };

    nodeGroups = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Labels this node carries in the browser mesh (locked: change them here, not in the dashboard); placement can target them.";
    };

    ephemeralUp = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Executable that provisions an ephemeral node and prints its JSON descriptor.";
    };

    ephemeralDown = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Executable called with an ephemeral node id to decommission it.";
    };

    publicUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Public or mesh base URL of this node.";
    };

    shareUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://browser.example.org";
      description = ''
        Base URL of public share links (`<shareUrl>/share/<node>/<token>`):
        the name the public reaches the mesh by. Serve its `/share/` path
        without a login in the reverse proxy; the daemon checks the token.
        `publicUrl` when null.
      '';
    };

    peers = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "List of peer browser-daemon base URLs for cluster meshing.";
    };

    allowedHosts = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "browser.example.org" ];
      description = ''
        Host names (optionally with `:port`) the daemon accepts in the `Host`
        header, besides the one of `publicUrl` and loopback. Add the names a
        reverse proxy or a mesh peer reaches this node by.
      '';
    };

    extensionOrigins = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "https://browser.example.org" ];
      description = "Exact HTTPS origins advertised to browser extensions in automatic daemon discovery.";
    };

    liveViewExtensions = lib.mkOption {
      type = lib.types.listOf lib.types.path;
      default = [ ];
      example = lib.literalExpression "[ ./my-extension ]";
      description = ''
        Live-view extensions: directories (or packages) with a `manifest.json`
        (see docs/extensions.md). The flake's module defaults to rbw's vault
        (`packages.rbw-extension`); without one the live view has no vault.
      '';
    };

    clusterSecret = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Shared cluster secret string. Deprecated: it ends up in the world-readable
        Nix store and on the command line. Use `clusterSecretFile`.
      '';
    };

    oidc = {
      enable = lib.mkEnableOption ''
        OpenID Connect sign-in. The dashboard (`/`) and the live view (`/handoff/`)
        send a browser without a valid sign-in cookie to the provider and hand out
        the cookie after a verified login, so no SSO gate is needed in front. Needs
        a cluster secret. Register the redirect URI
        `<scheme>://<host>/auth/oidc/callback` for every host the daemon is reached by
        (see docs/access-control.md)
      '';

      issuerUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://id.example.com/oauth2/openid/browser-daemon";
        description = ''
          Issuer of the provider; discovery is read from
          `<issuerUrl>/.well-known/openid-configuration`. Must be https.
        '';
      };

      clientId = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "browser-daemon";
        description = "Client id registered at the provider (a confidential client).";
      };

      clientSecretFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/secrets/browser-daemon/oidc-client-secret";
        description = ''
          Absolute path of a file with the client secret. Give a string, not a Nix
          path literal. systemd passes it to the service as a credential, so `user`
          need not be able to read it.
        '';
      };

      allowedGroups = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "browser-daemon-users" ];
        description = ''
          Groups of which a user must be in at least one, short names or SPNs
          (`admins` and `admins@id.example.com` are the same group). Adds the
          `groups_name` scope. Any user the provider signs in when empty.
        '';
      };
    };

    clusterSecretFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/run/secrets/browser-daemon/cluster-secret";
      description = ''
        Absolute path of a file with the shared cluster secret. Give a string,
        not a Nix path literal (that would copy the secret into the Nix store).
        The CLI and TUI read it from `$BROWSER_DAEMON_SECRET_FILE` when set.
      '';
    };

    recordingsDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.dataDir}/recordings";
      defaultText = lib.literalExpression ''"''${config.services.browser-daemon.dataDir}/recordings"'';
      description = "Directory where session screencast recordings are saved.";
    };

    browserForgetAfterHours = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 720;
      description = "Forget remembered browsers (extension nodes) that have not connected for this many hours, revoking their key. 0 keeps them until revoked.";
    };

    recordSessions = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to automatically record browser sessions by default.";
    };

    recordAudio = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether recordings take the session's sound too (needs `audio.enable`); a recording can still be started without.";
    };

    recordingMaxStorageMB = lib.mkOption {
      type = lib.types.ints.positive;
      default = 2048;
      description = "Maximum storage in MB allocated for session recordings before auto-vacuum.";
    };

    recordingMaxAgeHours = lib.mkOption {
      type = lib.types.ints.positive;
      default = 168; # 7 days
      description = "Maximum age in hours before recordings are pruned by auto-vacuum.";
    };

    recordingMaxCount = lib.mkOption {
      type = lib.types.ints.positive;
      default = 100;
      description = "Maximum number of recordings kept before auto-vacuum.";
    };

    sessionMemoryMaxMB = lib.mkOption {
      type = lib.types.nullOr lib.types.ints.positive;
      default = null;
      description = "Maximum memory per Chromium browser process in MB (sets --js-flags=--max-old-space-size=N).";
    };

    humanInput = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Reshape the mouse and keyboard input of Chromium automation clients to look human (curved pointer paths, typed characters, stepped wheel), unless a client opts out with `human_input=0`.";
    };

    adblock = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Make the ad blocker available to sessions (uBlock Origin Lite in Chromium, uBlock Origin in Firefox).";
      };
      default = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Block ads in new sessions unless they opt out with `adblock: false`.";
      };
      chromiumExtension = lib.mkOption {
        type = lib.types.package;
        default = adblockPkgs.ublock-origin-lite;
        defaultText = lib.literalExpression "(pkgs.callPackage ./adblock.nix { }).ublock-origin-lite";
        description = "Unpacked Chromium extension to load as the ad blocker.";
      };
      firefoxAddon = lib.mkOption {
        type = lib.types.path;
        default = "${adblockPkgs.ublock-origin-xpi}/ublock-origin.xpi";
        defaultText = lib.literalExpression ''"''${(pkgs.callPackage ./adblock.nix { }).ublock-origin-xpi}/ublock-origin.xpi"'';
        description = "Firefox add-on (.xpi) to install as the ad blocker.";
      };
    };

    socksProxy = {
      listen = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "10.0.0.5:1080";
        description = ''
          Serve a SOCKS5 proxy on this `IP:PORT` (or `[IPv6]:PORT`), so other nodes
          (their `proxies`) and any SOCKS5 client can route through this node's
          network. Off when null. With a cluster secret, the other nodes of the mesh
          log in with a login derived from it and offer this proxy as `node:<name>`,
          with nothing else configured. Destinations are limited like a session's: never
          this machine, link-local addresses or the mesh's daemons. Anything but
          loopback needs `allow` or `credentialsFile`. Open the port in the firewall
          yourself.
        '';
      };
      advertise = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "10.0.0.5";
        description = ''
          Address the peers reach the listener at, when it is not the host they know
          this node by (its `publicUrl` often is a reverse proxy that does not serve
          this port). Peers offer the listener as a proxy named `node:<this node>`.
        '';
      };
      allow = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "10.0.0.0/8" ];
        description = "Networks (CIDR or single addresses) allowed to connect; others are dropped.";
      };
      credentialsFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/secrets/browser-daemon/socks-credentials";
        description = ''
          Absolute path of a file with `user:password`; clients must log in with it
          (SOCKS5 user/password). Give a string, not a Nix path literal (that would
          copy it into the Nix store). Users of this proxy put the same login in
          their `proxies` URL (`socks5://user:password@host:1080`).
        '';
      };
    };

    httpProxy = {
      listen = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "10.0.0.5:3128";
        description = ''
          Serve an HTTP proxy on this `IP:PORT` (or `[IPv6]:PORT`) that the browsers
          of paired extensions route their traffic through, by any of this node's
          proxies (`proxies` and the peers' `node:<name>`) or by this node's own
          network. Off when null. Browsers log in with a password derived from the
          cluster secret, which a paired extension is handed over its connection
          (or `passwordFile`); the user part picks the proxy. A proxy that is down
          fails the connection, it never falls back to a direct one. Destinations are
          limited like a session's: never this machine, link-local addresses or the
          mesh's daemons. Anything but loopback needs a cluster secret or
          `passwordFile`. Open the port in the firewall yourself.
        '';
      };
      advertise = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "10.0.0.5";
        description = ''
          Host the browser reaches the listener at, when it is not the host the
          extension knows this daemon by (a reverse proxy in front of it does not
          serve this port).
        '';
      };
      allow = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "10.0.0.0/8" ];
        description = "Networks (CIDR or single addresses) allowed to connect; others are dropped.";
      };
      passwordFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/secrets/browser-daemon/http-proxy-password";
        description = ''
          Absolute path of a file with the password browsers log in with, instead of
          the one derived from the cluster secret. Give a string, not a Nix path
          literal (that would copy it into the Nix store).
        '';
      };
    };

    run = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Serve `POST /api/run`: Playwright scripts and steps sent by clients run on this
          node, in a Node.js process per run under Node's permission model. Needs a
          cluster secret; only the secret (not a viewer token) may start runs, and the
          `tokens` within their limits.
        '';
      };
      tokens = lib.mkOption {
        default = { };
        example = lib.literalExpression ''
          {
            statements = {
              tokenFile = "/run/secrets/browser-daemon/statements-token";
              profiles = [ "bank" ];
              scripts = [ (builtins.hashFile "sha256" ./statement.js) ];
              sites = [ "bank.example" ];
              proxy = "home";
            };
          }
        '';
        description = ''
          Run tokens: each starts the given scripts in the given profiles, and can do
          nothing else on the node (docs/access-control.md). For a client that should
          not hold the cluster secret. Remove an entry to revoke the token.
        '';
        type = lib.types.attrsOf (
          lib.types.submodule {
            options = {
              tokenFile = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = ''
                  Absolute path of a file with the token, at least 32 characters
                  (`openssl rand -hex 32`). Read by systemd, so the service user need
                  not have access. Give a string, not a Nix path literal (that would
                  copy it into the Nix store).
                '';
              };
              sha256 = lib.mkOption {
                type = lib.types.nullOr (lib.types.strMatching "[0-9a-fA-F]{64}");
                default = null;
                description = "SHA-256 of the token, instead of `tokenFile`. Only for a random token: anyone can read the Nix store.";
              };
              profiles = lib.mkOption {
                type = lib.types.nonEmptyListOf lib.types.str;
                description = "Names of the profiles it may use. A missing one is created on first use.";
              };
              scripts = lib.mkOption {
                type = lib.types.nonEmptyListOf (lib.types.strMatching "[0-9a-fA-F]{64}");
                description = "SHA-256 of each script it may run, as sent in `script`. Read a script before you allow it: it runs on this node.";
              };
              sites = lib.mkOption {
                type = lib.types.nonEmptyListOf lib.types.str;
                example = [ "bank.example" ];
                description = "Sites its runs may open: a domain (https, with its subdomains) or one origin such as `http://10.0.0.9:8080`.";
              };
              proxy = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                description = "Id of the proxy (`proxies`) its browsers have to use. A run in a browser that does not use it is refused.";
              };
            };
          }
        );
      };
      nodePackage = lib.mkPackageOption pkgs "nodejs-slim" { };
      playwrightCorePackage = lib.mkPackageOption pkgs "playwright-driver" { };
    };

    audio = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Give sessions audio: a PulseAudio server for the browsers, streamed to handoff on /audio.";
      };
      pulseaudioPackage = lib.mkPackageOption pkgs "pulseaudio" { };
      ffmpegPackage = lib.mkPackageOption pkgs "ffmpeg" { };
    };

    proxies = lib.mkOption {
      type = lib.types.listOf (
        lib.types.submodule {
          options = {
            id = lib.mkOption {
              type = lib.types.strMatching "[A-Za-z0-9._-]+";
              description = "Stable key that sessions and profiles refer to.";
            };
            name = lib.mkOption {
              type = lib.types.str;
              description = "Name shown in the dashboard.";
            };
            url = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "socks5://proxy.example:1080";
              description = ''
                Proxy URL: `socks5://`, `socks5h://`, `socks4://`, `http://` or `https://`.
                `socks5://user:password@host:port` and `http://user:password@host:port` log in,
                but the URL (the password with it) ends up in the Nix store: for a login use
                `urlFile`. Set exactly one of `url` and `urlFile`.
              '';
            };
            urlFile = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "/run/secrets/browser-daemon/exit-proxy-url";
              description = ''
                Absolute path of a file holding the proxy URL (read when the daemon starts;
                for example a sops-nix or agenix secret). Give a string, not a Nix path
                literal (that would copy it into the Nix store).
              '';
            };
          };
        }
      );
      default = [ ];
      description = "Upstream proxies sessions can be routed through, per session or as a profile default.";
    };

    agentLooks = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Icons and colors for agents. Off, the web UI has the same plain mark for all of them, and the CLI and TUI only their names (`--agent-looks false`).";
      };
      agents = lib.mkOption {
        type = lib.types.listOf (
          lib.types.submodule {
            options = {
              id = lib.mkOption {
                type = lib.types.strMatching "[a-z0-9._-]{1,64}";
                example = "claude-team";
                description = "The agent's name as its browser MCP reports it, without the version.";
              };
              kind = lib.mkOption {
                type = lib.types.nullOr (lib.types.strMatching "[a-z0-9._-]{1,64}");
                default = null;
                example = "claude";
                description = "The agent it is a variant of, whose mark it has, and whose color unless set here.";
              };
              label = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                example = "Claude Team";
                description = "Name shown in the web UI.";
              };
              icon = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
                example = "U+EC82";
                description = "A Nerd Font glyph for the TUI, or its code point. The web UI draws the mark of `kind`.";
              };
              color = lib.mkOption {
                type = lib.types.nullOr (lib.types.strMatching "#[0-9a-fA-F]{6}");
                default = null;
                example = "#af87ff";
                description = "Color of the mark.";
              };
            };
          }
        );
        default = [ ];
        description = "Looks of agents on top of the built-in ones (Claude, Codex, Antigravity, OpenCode and others).";
      };
    };

    idleTimeoutMinutes = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 30;
      description = "Stop sessions nobody used for this many minutes (0 = never). Sessions can override it.";
    };

    keepSessionsOnRestart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Leave the browsers (and their displays) running when the service stops or
        restarts, e.g. on a deploy: the next daemon adopts them, so sessions and
        their tabs survive. Sets `KillMode=process`. `systemctl stop` then leaves
        the sessions running too; stop them from the dashboard first, or turn
        this off to have every restart end them.
      '';
    };

    memoryMax = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Global systemd MemoryMax limit for browser-daemon service (e.g. '4G').";
    };

    memoryHigh = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Global systemd MemoryHigh threshold for browser-daemon service (e.g. '3.5G').";
    };

    cpuQuota = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Global systemd CPUQuota limit for browser-daemon service (e.g. '200%').";
    };

    secretAgent = {
      enable = lib.mkEnableOption ''
        the secret agent (`browser-daemon secret-agent`). It serves a user's rbw
        vault to the live views of `secretAgent.nodes`: the passkeys approved
        there and the logins of their vault button. Nodes without an agent
        have no vault'';
      user = lib.mkOption {
        type = lib.types.str;
        example = "alice";
        description = "User whose rbw vault is served: the agent, rbw and rbw-agent run as them.";
      };
      nodes = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = lib.optional cfg.enable "http://${cfg.bind}";
        defaultText = lib.literalExpression ''lib.optional config.services.browser-daemon.enable "http://''${config.services.browser-daemon.bind}"'';
        example = [ "https://browser.example.org" ];
        description = "Base URLs of the nodes to serve; this host's node by default.";
      };
      clusterSecretFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = cfg.clusterSecretFile;
        defaultText = lib.literalExpression "config.services.browser-daemon.clusterSecretFile";
        description = ''
          File with the cluster secret of the nodes served. systemd hands it to
          the agent as a credential: it need not be readable by `user`.
        '';
      };
      rbwPackage = lib.mkPackageOption pkgs "rbw" { };
      unlockWebhook = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "http://homeassistant:8123/api/webhook/rbw_unlock_request";
        description = ''
          Webhook asked (POST `{"host", "agent"}`) to unlock rbw on the phone
          when a request needs the locked vault. Without it, such requests fail.
        '';
      };
      unlockHost = lib.mkOption {
        type = lib.types.str;
        default = config.networking.hostName;
        defaultText = lib.literalExpression "config.networking.hostName";
        description = "Host name the unlock webhook should unlock rbw on.";
      };
      notifyWebhook = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          Webhook told (POST `{"message"}`) about every login filled into a site
          its vault entry is not saved for. The fill goes ahead; this is the notice.
        '';
      };
      rbwApi = {
        url = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "https://vault.example.org:24871";
          description = ''
            HTTPS origin of rbw-agent's remote API (rbw 2.47 and later). With
            it, the agent uses only the API (what is granted to its clients),
            not the rbw command, so rbw-agent may be on another host.
          '';
        };
        caFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "CA certificate of the rbw API (`rbw api client create` prints it).";
        };
        clients = lib.mkOption {
          type = lib.types.listOf (
            lib.types.submodule {
              options = {
                certFile = lib.mkOption {
                  type = lib.types.str;
                  description = "Client certificate.";
                };
                keyFile = lib.mkOption {
                  type = lib.types.str;
                  description = "Client private key, outside the Nix store; handed over as a systemd credential.";
                };
              };
            }
          );
          default = [ ];
          description = "One client identity per rbw account served.";
        };
      };
    };
  };

  config = lib.mkMerge [
    (lib.mkIf cfg.enable {
      assertions = [
        {
          assertion = (cfg.ephemeralUp == null) == (cfg.ephemeralDown == null);
          message = "services.browser-daemon: ephemeralUp and ephemeralDown must be set together.";
        }
        {
          assertion = cfg.clusterSecret == null || cfg.clusterSecretFile == null;
          message = "services.browser-daemon: set only one of clusterSecret and clusterSecretFile.";
        }
        {
          assertion =
            cfg.clusterSecretFile == null
            || (
              lib.hasPrefix "/" cfg.clusterSecretFile
              && !(lib.hasPrefix "${builtins.storeDir}/" cfg.clusterSecretFile)
            );
          message = "services.browser-daemon.clusterSecretFile must be an absolute path outside the Nix store (a string, not a path literal).";
        }
        {
          assertion = lib.all (p: (p.url == null) != (p.urlFile == null)) cfg.proxies;
          message = "services.browser-daemon.proxies: set exactly one of url and urlFile for each proxy.";
        }
        {
          assertion = lib.all (
            p:
            p.urlFile == null
            || (lib.hasPrefix "/" p.urlFile && !(lib.hasPrefix "${builtins.storeDir}/" p.urlFile))
          ) cfg.proxies;
          message = "services.browser-daemon.proxies: urlFile must be an absolute path outside the Nix store (a string, not a path literal).";
        }
        {
          assertion =
            cfg.socksProxy.credentialsFile == null
            || (
              lib.hasPrefix "/" cfg.socksProxy.credentialsFile
              && !(lib.hasPrefix "${builtins.storeDir}/" cfg.socksProxy.credentialsFile)
            );
          message = "services.browser-daemon.socksProxy.credentialsFile must be an absolute path outside the Nix store (a string, not a path literal).";
        }
        {
          assertion =
            cfg.httpProxy.passwordFile == null
            || (
              lib.hasPrefix "/" cfg.httpProxy.passwordFile
              && !(lib.hasPrefix "${builtins.storeDir}/" cfg.httpProxy.passwordFile)
            );
          message = "services.browser-daemon.httpProxy.passwordFile must be an absolute path outside the Nix store (a string, not a path literal).";
        }
        {
          assertion =
            cfg.httpProxy.listen == null
            || builtins.match "([[][0-9a-fA-F:.]+[]]|[0-9.]+):[0-9]{1,5}" cfg.httpProxy.listen != null;
          message = "services.browser-daemon.httpProxy.listen must be IP:PORT (or [IPv6]:PORT).";
        }
        {
          assertion =
            cfg.socksProxy.listen == null
            || builtins.match "([[][0-9a-fA-F:.]+[]]|[0-9.]+):[0-9]{1,5}" cfg.socksProxy.listen != null;
          message = "services.browser-daemon.socksProxy.listen must be IP:PORT (or [IPv6]:PORT).";
        }
        {
          assertion = builtins.match "([[][0-9a-fA-F:.]+[]]|[0-9.]+):[0-9]{1,5}" cfg.bind != null;
          message = "services.browser-daemon.bind must be IP:PORT (or [IPv6]:PORT), got `${cfg.bind}`.";
        }
        {
          assertion = cfg.run.enable -> (cfg.clusterSecret != null || cfg.clusterSecretFile != null);
          message = "services.browser-daemon.run needs a cluster secret (clusterSecretFile): runs execute code on the node.";
        }
        {
          assertion = cfg.run.tokens != { } -> cfg.run.enable;
          message = "services.browser-daemon.run.tokens needs run.enable.";
        }
        {
          assertion = lib.all (
            t:
            (t.tokenFile == null) != (t.sha256 == null)
            && (
              t.tokenFile == null
              || (lib.hasPrefix "/" t.tokenFile && !(lib.hasPrefix "${builtins.storeDir}/" t.tokenFile))
            )
          ) (lib.attrValues cfg.run.tokens);
          message = "services.browser-daemon.run.tokens: each needs either a tokenFile (absolute, outside the Nix store) or a sha256.";
        }
        {
          assertion =
            cfg.oidc.enable
            -> (
              cfg.oidc.issuerUrl != null
              && cfg.oidc.clientId != null
              && cfg.oidc.clientSecretFile != null
              && lib.hasPrefix "/" cfg.oidc.clientSecretFile
              && !(lib.hasPrefix "${builtins.storeDir}/" cfg.oidc.clientSecretFile)
              && (cfg.clusterSecret != null || cfg.clusterSecretFile != null)
            );
          message = "services.browser-daemon.oidc needs issuerUrl, clientId, a clientSecretFile (absolute, outside the Nix store) and a cluster secret.";
        }
        {
          assertion = cfg.video.enable -> cfg.displayMode == "per-session";
          message = "services.browser-daemon.video needs displayMode = \"per-session\" (each session's screen is captured on its own).";
        }
      ];

      warnings =
        lib.optional (cfg.clusterSecret != null)
          "services.browser-daemon.clusterSecret is deprecated: it lands in the Nix store and on the command line. Use clusterSecretFile."
        ++ lib.optional (
          cfg.peers != [ ] && cfg.clusterSecret == null && cfg.clusterSecretFile == null
        ) "services.browser-daemon.peers is set without a cluster secret: the mesh will not authenticate.";

      # A dataDir outside /var/lib cannot be a StateDirectory.
      systemd.tmpfiles.rules = lib.mkIf (stateDirectory == null) [
        "d ${cfg.dataDir} 0700 ${cfg.user} ${cfg.group} -"
      ];

      users.users.${cfg.user} = {
        isSystemUser = true;
        inherit (cfg) group;
        home = cfg.dataDir;
      };
      users.groups.${cfg.group} = { };

      fonts.packages = [
        pkgs.dejavu_fonts
        pkgs.noto-fonts
        pkgs.noto-fonts-color-emoji
        pkgs.noto-fonts-cjk-sans
      ];

      # `browser-daemon tui` for the people on the host.
      environment.systemPackages = [ cfg.package ];
      environment.variables = lib.mkIf (cfg.clusterSecretFile != null) {
        BROWSER_DAEMON_SECRET_FILE = cfg.clusterSecretFile;
      };

      systemd.services = {
        browser-daemon-pulse = lib.mkIf cfg.audio.enable {
          description = "PulseAudio for browser-daemon sessions";
          wantedBy = [ "multi-user.target" ];
          environment = {
            HOME = pulseDir;
            PULSE_RUNTIME_PATH = pulseDir;
            PULSE_STATE_PATH = "${pulseDir}/state";
          };
          serviceConfig = {
            ExecStart = lib.concatStringsSep " " [
              "${cfg.audio.pulseaudioPackage}/bin/pulseaudio"
              "--daemonize=no"
              "--exit-idle-time=-1"
              "--use-pid-file=no"
              "--realtime=no"
              "--high-priority=no"
              "--log-target=stderr"
              "-n"
              "-F"
              "${pulseConfig}"
            ];
            Restart = "always";
            RestartSec = 2;
            User = cfg.user;
            Group = cfg.group;
            RuntimeDirectory = "browser-daemon-pulse";
            RuntimeDirectoryMode = "0750";
          };
        };

        browser-daemon-xvfb = lib.mkIf (cfg.displayMode == "shared") {
          description = "Xvfb virtual display for browser-daemon";
          wantedBy = [ "multi-user.target" ];
          serviceConfig = {
            ExecStart = "${cfg.xvfbPackage}/bin/Xvfb ${cfg.display} -screen 0 ${toString screenWidth}x${toString screenHeight}x24 -nolisten tcp -noreset";
            ExecStartPost = parkPointer;
            Restart = "always";
            RestartSec = 2;
            User = cfg.user;
            Group = cfg.group;
          };
        };

        browser-daemon = {
          description = "Native remote browser daemon";
          wantedBy = [ "multi-user.target" ];
          wants =
            lib.optional (cfg.displayMode == "shared") "browser-daemon-xvfb.service"
            ++ lib.optional cfg.audio.enable "browser-daemon-pulse.service";
          after =
            lib.optional (cfg.displayMode == "shared") "browser-daemon-xvfb.service"
            ++ lib.optional cfg.audio.enable "browser-daemon-pulse.service";
          path = [
            pkgs.gnutar
            pkgs.gzip
          ];
          serviceConfig = {
            ExecStart = lib.concatStringsSep " " (
              [
                "${cfg.package}/bin/browser-daemon"
                "run"
                "--bind"
                cfg.bind
                "--chromium"
                (lib.getExe cfg.chromiumPackage)
                "--display"
                cfg.display
                "--profile-dir"
                "${cfg.dataDir}/profiles"
                "--recordings-dir"
                cfg.recordingsDir
                "--recording-max-storage-mb"
                (toString cfg.recordingMaxStorageMB)
                "--recording-max-age-hours"
                (toString cfg.recordingMaxAgeHours)
                "--recording-max-count"
                (toString cfg.recordingMaxCount)
                "--record-audio"
                (lib.boolToString cfg.recordAudio)
                "--record-sessions"
                (lib.boolToString cfg.recordSessions)
                "--browser-forget-after-hours"
                (toString cfg.browserForgetAfterHours)
                "--ffmpeg"
                (lib.getExe cfg.audio.ffmpegPackage)
                "--max-sessions"
                (toString cfg.maxSessions)
                "--default-width"
                (toString cfg.defaultWidth)
                "--default-height"
                (toString cfg.defaultHeight)
                "--node-name"
                cfg.nodeName
                "--idle-timeout-minutes"
                (toString cfg.idleTimeoutMinutes)
                "--adblock-default"
                (lib.boolToString cfg.adblock.default)
                "--human-input-default"
                (lib.boolToString cfg.humanInput)
              ]
              ++ lib.concatMap (group: [
                "--node-group"
                group
              ]) cfg.nodeGroups
              ++ lib.optionals (cfg.ephemeralUp != null && cfg.ephemeralDown != null) [
                "--ephemeral-up"
                cfg.ephemeralUp
                "--ephemeral-down"
                cfg.ephemeralDown
              ]
              ++ lib.optionals cfg.adblock.enable [
                "--chromium-adblock"
                "${cfg.adblock.chromiumExtension}"
                "--firefox-adblock"
                "${cfg.adblock.firefoxAddon}"
              ]
              ++ lib.optionals (cfg.displayMode == "per-session") [
                "--display-mode"
                "per-session"
                "--xvfb"
                "${cfg.xvfbPackage}/bin/Xvfb"
                "--xdotool"
                (lib.getExe pkgs.xdotool)
              ]
              ++ lib.optionals cfg.video.enable [
                "--video-encoder"
                cfg.video.encoder
                "--video-ffmpeg"
                (lib.getExe cfg.video.ffmpegPackage)
                "--vaapi-device"
                cfg.video.vaapiDevice
              ]
              ++ lib.optionals cfg.gpu.enable [
                "--chromium-gpu"
                "vulkan"
              ]
              ++ lib.optionals cfg.audio.enable [
                "--pulse-server"
                "${pulseDir}/native"
                "--pactl"
                "${cfg.audio.pulseaudioPackage}/bin/pactl"
              ]
              ++ lib.optionals (cfg.proxies != [ ]) [
                "--proxies-file"
                "${(pkgs.formats.json { }).generate "browser-daemon-proxies.json" (
                  map (
                    p:
                    {
                      inherit (p) id name;
                    }
                    // lib.optionalAttrs (p.url != null) { inherit (p) url; }
                    // lib.optionalAttrs (p.urlFile != null) { url_file = p.urlFile; }
                  ) cfg.proxies
                )}"
              ]
              ++ lib.optionals (!cfg.agentLooks.enable) [
                "--agent-looks"
                "false"
              ]
              ++ lib.optionals (cfg.agentLooks.enable && cfg.agentLooks.agents != [ ]) [
                "--agents-file"
                "${(pkgs.formats.json { }).generate "browser-daemon-agents.json" (
                  map (lib.filterAttrs (_: value: value != null)) cfg.agentLooks.agents
                )}"
              ]
              ++ lib.optionals (cfg.socksProxy.listen != null) (
                [
                  "--socks-listen"
                  cfg.socksProxy.listen
                ]
                ++ lib.optionals (cfg.socksProxy.advertise != null) [
                  "--socks-advertise"
                  cfg.socksProxy.advertise
                ]
                ++ lib.concatMap (n: [
                  "--socks-allow"
                  n
                ]) cfg.socksProxy.allow
                ++ lib.optionals (cfg.socksProxy.credentialsFile != null) [
                  "--socks-credentials-file"
                  cfg.socksProxy.credentialsFile
                ]
              )
              ++ lib.optionals (cfg.httpProxy.listen != null) (
                [
                  "--http-proxy-listen"
                  cfg.httpProxy.listen
                ]
                ++ lib.optionals (cfg.httpProxy.advertise != null) [
                  "--http-proxy-advertise"
                  cfg.httpProxy.advertise
                ]
                ++ lib.concatMap (n: [
                  "--http-proxy-allow"
                  n
                ]) cfg.httpProxy.allow
                ++ lib.optionals (cfg.httpProxy.passwordFile != null) [
                  "--http-proxy-password-file"
                  cfg.httpProxy.passwordFile
                ]
              )
              ++ lib.optionals (cfg.publicUrl != null) [
                "--public-url"
                cfg.publicUrl
              ]
              ++ lib.optionals (cfg.shareUrl != null) [
                "--share-url"
                cfg.shareUrl
              ]
              ++ lib.concatMap (p: [
                "--peer"
                p
              ]) cfg.peers
              ++ lib.concatMap (h: [
                "--allowed-host"
                h
              ]) cfg.allowedHosts
              ++ lib.concatMap (origin: [
                "--extension-origin"
                origin
              ]) cfg.extensionOrigins
              ++ lib.concatMap (dir: [
                "--extension-dir"
                "${dir}"
              ]) cfg.liveViewExtensions
              ++ lib.optionals (cfg.clusterSecretFile != null) [
                "--cluster-secret-file"
                cfg.clusterSecretFile
              ]
              ++ lib.optionals (cfg.clusterSecret != null) [
                "--cluster-secret"
                cfg.clusterSecret
              ]
              ++ lib.optionals cfg.oidc.enable (
                [
                  "--oidc-issuer-url"
                  cfg.oidc.issuerUrl
                  "--oidc-client-id"
                  cfg.oidc.clientId
                  "--oidc-client-secret-file"
                  "%d/oidc-client-secret"
                ]
                ++ lib.concatMap (g: [
                  "--oidc-allowed-group"
                  g
                ]) cfg.oidc.allowedGroups
              )
              ++ lib.optionals (cfg.firefoxPackage != null) [
                "--firefox"
                (lib.getExe cfg.firefoxPackage)
              ]
              ++ lib.optionals cfg.run.enable [
                "--run-node"
                (lib.getExe cfg.run.nodePackage)
                "--playwright-core"
                "${cfg.run.playwrightCorePackage}"
              ]
              ++ lib.optionals (cfg.run.tokens != { }) [
                "--run-tokens"
                "${runTokens}"
              ]
              ++ lib.optionals (cfg.sessionMemoryMaxMB != null) [
                "--max-session-memory-mb"
                (toString cfg.sessionMemoryMaxMB)
              ]
            );
            LoadCredential =
              lib.optional cfg.oidc.enable "oidc-client-secret:${cfg.oidc.clientSecretFile}"
              ++ lib.mapAttrsToList (name: t: "${runTokenCredential name}:${t.tokenFile}") (
                lib.filterAttrs (_: t: t.tokenFile != null) cfg.run.tokens
              );
            # Every proxied connection takes two descriptors; the usual soft limit is 1024.
            LimitNOFILE = lib.mkDefault 65536;
            Restart = "always";
            RestartSec = 2;
            KillMode = lib.mkIf cfg.keepSessionsOnRestart "process";
            User = cfg.user;
            Group = cfg.group;
            StateDirectory = lib.mkIf (stateDirectory != null) stateDirectory;
            StateDirectoryMode = "0700";
            UMask = "0077";
            # Hardening. User namespaces stay allowed (the Chromium sandbox needs
            # them), as does W^X-violating JIT memory. /dev is not restricted, so
            # the GPU render node (/dev/dri) and audio keep working.
            NoNewPrivileges = true;
            ProtectSystem = "strict";
            ReadWritePaths = [
              cfg.dataDir
              "-${cfg.recordingsDir}"
              "-${pulseDir}"
              # The real /tmp, not a private one: browsers and their X displays
              # outlive a daemon restart (keepSessionsOnRestart), and systemd would
              # empty a private /tmp when the old daemon stops, under their feet
              # (uploads, throwaway profiles, X locks). The daemon's own files there
              # are 0700/0600 (UMask) instead.
              "/tmp"
              "/var/tmp"
            ];
            ProtectHome = true;
            PrivateTmp = false;
            ProtectKernelTunables = true;
            ProtectKernelModules = true;
            ProtectKernelLogs = true;
            ProtectControlGroups = true;
            RestrictAddressFamilies = [
              "AF_UNIX"
              "AF_INET"
              "AF_INET6"
              "AF_NETLINK"
            ];
            LockPersonality = true;
            RestrictRealtime = true;
            SystemCallArchitectures = "native";
            CapabilityBoundingSet = "";
            WorkingDirectory = cfg.dataDir;
            MemoryMax = lib.mkIf (cfg.memoryMax != null) cfg.memoryMax;
            MemoryHigh = lib.mkIf (cfg.memoryHigh != null) cfg.memoryHigh;
            CPUQuota = lib.mkIf (cfg.cpuQuota != null) cfg.cpuQuota;
          };
        };
      };
    })

    (lib.mkIf cfg.secretAgent.enable {
      assertions = [
        {
          assertion = sa.clusterSecretFile != null;
          message = "services.browser-daemon.secretAgent needs a clusterSecretFile (its own or the node's).";
        }
        {
          assertion = sa.nodes != [ ];
          message = "services.browser-daemon.secretAgent.nodes is empty: there is no node to serve.";
        }
        {
          assertion = sa.rbwApi.url == null || (sa.rbwApi.caFile != null && sa.rbwApi.clients != [ ]);
          message = "services.browser-daemon.secretAgent.rbwApi needs caFile and at least one client.";
        }
      ];

      systemd.services.browser-daemon-secret-agent = {
        description = "browser-daemon secret agent (rbw vault of ${sa.user})";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [ "network-online.target" ] ++ lib.optional cfg.enable "browser-daemon.service";
        # rbw starts rbw-agent when none runs.
        path = [ sa.rbwPackage ];
        serviceConfig = {
          User = sa.user;
          ExecStart = secretAgentStart;
          LoadCredential = [
            "cluster-secret:${sa.clusterSecretFile}"
          ]
          ++ lib.optionals (sa.rbwApi.url != null) (
            [ "rbw-api-ca:${sa.rbwApi.caFile}" ]
            ++ lib.concatLists (
              lib.imap0 (i: c: [
                "rbw-api-cert-${toString i}:${c.certFile}"
                "rbw-api-key-${toString i}:${c.keyFile}"
              ]) sa.rbwApi.clients
            )
          );
          Restart = "always";
          RestartSec = 10;
        };
      };
    })
  ];
}
