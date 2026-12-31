# Changelog

## [Unreleased]

### Added

* **Run tokens** (`services.browser-daemon.run.tokens`, `--run-tokens`): a program can
  start given Playwright scripts in given profiles, on given sites and through a given
  proxy, without the cluster secret. Its browsers give way when somebody else needs a
  session ([Run tokens](docs/access-control.md#run-tokens)). Nothing changes on a node
  without one.

## [0.26.0] - 2026-12-30

### Added

* **Save page** in the live view's session menu downloads the tab as one self-contained
  HTML file, made by SingleFile ([Save page](docs/live-view.md#save-page)). Agents have
  it as `browser_save_page`.
* Agents can have a label, icon and color of your own (`--agents-file`,
  `services.browser-daemon.agentLooks.agents`), so accounts of one agent can be told
  apart in the dashboard, the live view, `session list` and the TUI, which has their
  icons now. `--agent-looks false` turns icons and colors of agents off
  ([Agent looks](docs/mcp.md#agent-looks)).
* `browser_passkey` takes an `account` for sites with passkeys of several accounts
  (github.com refused these sign-ins before), and `status=true` tells an agent how
  the last sign-in went, with the accounts to choose from.

### Changed

* Home Assistant integration: needs Home Assistant 2026.8 or newer, which it already
  relied on. Devices are looked up without the call that stops working in 2027.8.

### Fixed

* Home Assistant integration: a duplicate key in `services.yaml`.

## [0.25.0] - 2026-12-29

### Fixed

* Live view: the passkey prompt offers only the vault's passkeys the site accepts
  (its `allowCredentials`), so after entering a username on accounts.google.com
  only that account is listed. Needs rbw 2.63; with an older one all are listed.
* An agent's passkey sign-in with several matching passkeys says so instead of
  "RBW API refused the request (HTTP 400)".
* A profile could be opened by a second browser while its last one was still
  quitting. It now stays taken until that browser is gone: launches wait, a backup
  or clone is refused meanwhile.
* A client that timed out while a session was stopping could get the browser killed
  before its cookies were saved, and one that disconnected during a launch could
  leave a session without downloads, passkeys or recording.
* Backing up, restoring or cloning a large profile no longer holds up launches of
  other profiles.
* "Save as profile" no longer turns vault access back on.
* An invalid request no longer uses up an ephemeral node.
* A hung browser or an unresponsive node no longer makes a node's sessions vanish
  from the dashboard, and tabs, passkeys and autofill no longer wait for another
  session's hung browser.
* `/json/new` refuses a malformed `session_id` instead of starting a new browser.
* Automation clients connect faster when the mesh has many nodes.
* Home Assistant: no false session started/stopped events after a restart or when a
  node does not answer; timeouts are reported as connection errors.
* Live view: a slow device skips to the next keyframe instead of showing a
  corrupted H.264 picture.
* Recordings survive a browser that is busy for a few seconds, and one that ended no
  longer shows as running. Recording no longer delays the live view's frames.
* The overview no longer rereads the metadata of every recording every two seconds.
* Firefox: a refused event subscription is reported to the client and no longer ends
  other clients' events.
* Passkey requests that ran out of time are no longer sent to a returning secret
  agent.
* Shared browsers: several viewers of a tab no longer stop each other's picture
  (Chromium), typing no longer overtakes a click (Firefox), the tab list no longer
  waits for icons, and a busy browser says so. Passkeys work after a share is
  switched from view-only to control, text and PDF work on view-only tabs, and a
  reconnect keeps the proxy choice.
* Many viewers of a shared browser tab cost one screenshot, not one each.
* Connections that have not signed in no longer use up the slots for browsers.
* Dashboard: only the visible section is drawn, and one hung browser no longer holds
  up the other sessions' pictures.
* Live view: shared downloads are fetched when wanted, not by every open view.
* Merging recordings never deletes one that could not be read in full.
* Recordings recover from a lost screenshot or a crashed screen grabber; a full disk
  ends them as interrupted. Seeking works with non-ASCII page titles.
* Two label changes at once no longer undo each other, and the overview no longer
  rereads every note and label file.
* Clearing or moving a profile and merging recordings finish when the client
  disconnects; an abandoned video export is stopped and cleaned up.
* Proxies: a failed connection no longer ends a listener for good, and the NixOS
  service may open more files.
* An ephemeral node without a lifetime is destroyed after an hour without an answer.
* OIDC: the first sign-in after a key rotation works, and a slow provider no longer
  holds up every login.
* MCP: the browser tools restart on the same profile after a crash, cancelling a call
  stops it in the browser, and masking a card's CVV or expiry date no longer breaks
  screenshots and element references. `browser_fetch` stops reading after 64 KiB.
* Home Assistant: actions reach other nodes and survive a reload, an unknown
  `entry_id` is an error, a refused secret asks for a new one, and the long lists of
  the counters stay out of the recorder database.
* Slow operations no longer time out early in the CLI, TUI, Python client and Home
  Assistant.
* `session vault` works for sessions on other nodes, and `extension list` shows when a
  pairing expires.
* TUI: quitting no longer waits for an open player, and a bad idle time is reported.
* Python client: `node=` accepts the daemon's own name, and `find_profile` takes
  `node=`.

### Security

* A viewer sign-in could reach every route of an ephemeral node through its live
  view, `/api/run` included, with an encoded `..` in the path.
* `browser_export_auth` and `browser_fetch` sent the cluster secret to an ephemeral
  node, which has a credential of its own (and refused the call).
* Pages in a browser could reach the daemon through the machine's other addresses, and
  the IPv6 metadata address of cloud providers.
* The password check of the SOCKS proxy could take an empty password for one whose
  length is a multiple of 256.
* MCP: HAR files held OAuth codes in `Location` and `Referer` headers and tokens in
  form-encoded answers; login files exported by a killed server stayed on the disk; a
  censored screenshot could miss secrets in long texts, and is now refused when a page
  has too much text to check.

### Changed

* Cloning a profile that is in use is refused; stop its session first.
* Home Assistant: the default node and profile of the options now apply to
  `create_session` and `run`; they did nothing before.
* Bundled rbw 2.63.0, and dependency updates.

## [0.24.1] - 2026-12-18

### Added

* Firefox containers: `tabs new --container NAME` and `tabs open --container NAME`,
  `container` in `POST /v1/tabs/open` and in the MCP tool `browser_shared_open_tab`
  open the tab in that container (by name or `cookieStoreId`) of an extension
  browser. The Firefox extension asks for the `contextualIdentities` permission.
  Chromium has no containers and refuses the option.
* Native OpenID Connect sign-in (`services.browser-daemon.oidc.*`, `--oidc-issuer-url`,
  `--oidc-client-id`, `--oidc-client-secret-file`, `--oidc-allowed-group`): the
  dashboard and the live view send a browser without a sign-in to the provider
  (authorization code with PKCE, `state` and `nonce`, ID token verified against
  the provider's keys, optional group check) and hand out the `bd_auth` cookie
  after it, so no SSO gate is needed in front. Routes `/auth/oidc/login`,
  `/callback` and `/logout`; see
  [Access control](docs/access-control.md#openid-connect-sign-in). Without it
  nothing changes. Behind a proxy that rewrites `Host`, the OIDC redirect URI
  follows the first `X-Forwarded-Host` value when the node answers to it.
* Container image `ghcr.io/pschmitt/browser-daemon` (`linux/amd64`, `linux/arm64`),
  built with Nix (`.#docker`), with Chromium and Firefox (both with uBlock Origin),
  and a Home Assistant app (`browser-daemon/`) that runs it. Every `vX.Y.Z` tag
  publishes the matching image tag.
* Nix: the Home Assistant integration is packaged as `packages.<system>.browser_daemon`
  and `pkgs.home-assistant-custom-components.browser_daemon` (`overlays.default`).

### Changed

* A plain-HTTP `public_url` and mesh peer URLs (for example on a private VPN,
  as the Home Assistant app uses) no longer break the extension origins: only
  URLs that qualify (HTTPS or loopback) become extension origins.
* Terminal previews stay stable when several tmux clients show the TUI.
* Bundled rbw 2.56.2, and dependency updates.

### Fixed

* The Firefox favicon has its proper proportions.

## [0.24.0] - 2026-12-10

### Added

* `browser_passkey_create entry=... site=...` registers a passkey
  (`navigator.credentials.create()`) into a named vault login: the node's
  secret agent runs `rbw passkey create` (rbw 2.53 and later), so later
  sign-ins work with `browser_passkey`. Explicit entry and site, time-limited,
  one-shot by default; the agent only learns the entry, site and a hash of the
  credential id.
* A passkey registration a person starts in the live view is answered from the
  vault too: the passkey prompt shows the site, the request's user name and a
  login picker (the site's logins or a vault search, or a new login), replaces an
  existing passkey only after a second click, and Cancel fails `create()` with
  `NotAllowedError`. Needs rbw 2.53 or later (`rbw passkey create --new`).
* Live view: holding a finger still presses the left button and keeps it down
  until the finger lifts, so press-and-hold buttons work from a phone; moving
  meanwhile drags as before.
* Live view: **Multi-touch to page** (Screen settings, Chromium) sends two or
  more fingers to the page as real touch points (maps, pinch-zoom inside the
  page) instead of zooming the view.

### Changed

* Live view with an AI agent at work: a passkey request, file chooser or
  dialog the agent caused is left to the agent and shown as a note with
  **Handle it myself**, instead of the view's prompt taking it over; passkey
  requests on a site the agent armed for go to the agent. The node reports the
  agent's last action and arming at `GET /api/sessions/{id}/agent`. See
  [docs/live-view.md](docs/live-view.md#agent-or-person).

* Live view: right-click on touch is now a two-finger tap; a held finger no
  longer right-clicks when it lifts.

## [0.23.13] - 2026-12-05

### Added

* `browser_shared_command` has a `select` action that picks an option of a
  native `<select>` (by value, label or index) and fires `input` and `change`.
  Arrow keys and typing on a focused `<select>` now change it too.
* `click`, `type` and `select` on a shared tab take a target instead of a point:
  `selector`, `name` (accessible name, label or text) or a snapshot's `element`,
  with `frame` for an iframe; selectors and names are also found in frames.
* `show_inputs: true` on a shared screenshot shows ordinary filled fields;
  credentials stay censored.
* `browser_shared_nodes` filters by browser `name` and tab `url`.

### Changed

* Shared-tab snapshots list each frame once and are capped at 150 elements and
  8000 characters by default (`visible`, `frame`, `limit`, `text` narrow them);
  elements carry their snapshot index, id and `<select>` options. Chromium gets
  the same snapshot instead of the accessibility tree.
* `browser_shared_nodes` leaves favicons out unless `favicons: true`.
* The shared screenshot reply states the scale between image and CSS pixels.
* Updated the Rust dependencies (ratatui-image 12, psl) and the flake inputs.

### Fixed

* `browser_shared_command` refuses unknown arguments and params (such as a
  `frame` outside `params`) instead of ignoring them and reporting success.
* Shared-tab errors say what failed, e.g. that `evaluate` needs the Firefox
  companion, instead of a generic "permission was denied" message.

## [0.23.12] - 2026-12-04

### Fixed

* Downloads started by an automation client (Playwright, the MCP's
  `browser_*` tools) no longer get cancelled at once. The client's download
  folder is on its own machine and the browser could not write to it; the
  daemon now points it at the session's download folder, so the file is
  listed and can be saved with `browser-daemon session download`.

### Changed

* Updated the Rust dependencies.

## [0.23.11] - 2026-12-03

### Added

* `tabs close --force` (`POST /v1/tabs/{id}/close?force=true`, scope
  `tabs:debug`) closes local Chromium tabs past their "Leave site?"
  confirmation, such as a running Teams call: the extension attaches the
  debugger for the close and accepts that dialog only.

### Changed

* Paired browsers keep their key for 30 days instead of 24 hours without
  connecting, so a browser used every few days is no longer rejected
  ("Pairing rejected (1005)").
* Updated RBW to 2.49.1 and the Rust dependencies and flake inputs.

### Fixed

* A profile split between two nodes (a replica took over while the owner
  was away and the owner came back with a persistent session) settles in
  favour of the copy a browser runs on, instead of refusing placement with
  409 until the session ends.
* The copy that wins such a split gets a generation above every losing copy,
  so a stale replica no longer looks current.

## [0.23.10] - 2026-11-28

### Added

* MCP secret and card fills can use the local read-only RBW MCP server,
  sharing the local vault agent without RBW API client credentials.

### Changed

* Updated the Nixpkgs and RBW inputs and refreshed the public suffix list.

### Fixed

* The handover view keeps the selected tab, address and picture in sync when
  a site opens a popup or you switch back while it loads.
* Chromium popups can start navigating as soon as their passkey hook is queued,
  avoiding a delay of about 40 seconds.

## [0.23.9] - 2026-11-27

### Changed

* Updated rbw to 2.48.4 and refreshed Rust dependencies.

### Fixed

* MCP secret fills use the vault controller when no local RBW API credentials
  are configured, so MCP clients can start on other machines. Card fills still
  require a direct RBW API connection.

## [0.23.8] - 2026-11-25

### Changed

* `tabs new` opens the new tab in the foreground. Use `--background` or
  `--no-activate` to leave the current tab in focus. Tabs opened by MCP
  stay in the background.
* Tab listing filters now belong to listing commands. `tabs new --active`
  is a usage error. `node --local` applies to listing and looking up local
  browser nodes.

## [0.23.7] - 2026-11-25

### Added

* Profiles can replicate within a pool: `profile set NAME --pool LABEL`
  (`"pool"` in `PATCH /api/profiles/<name>`) keeps a replica on every other
  node carrying that label, synced whenever the profile is free (after each of
  its sessions, and every five minutes) with only the files that changed and
  without caches. Opening the profile on another node of its pool is a handoff
  instead of a full transfer; when its owner is unreachable, the newest
  replica takes over, and a returning older copy steps down after a backup.
  A session that starts during a sync stops it instead of waiting, and one
  started directly on a node with a replica takes the profile over instead of
  creating an empty one. The dashboard shows each pooled profile's replica
  status and sets its pool.
  See [docs/profiles.md](docs/profiles.md#replication-within-a-pool).

* Extension browsers appear in the TUI's Sessions and Nodes tabs. The TUI
  and dashboard session dialogs can open a browser's live view or add a tab.
* `tabs new --node NAME` (also `--daemon`) targets a browser or a managed
  session host. `--local` restricts lookup to this machine. Use
  `--tab-group NAME` to reuse or create a group in an extension browser.
* MCP's `browser_shared_open_tab` opens tabs in extension browsers. Only
  MCP-opened tabs use the Agents group and idle cleanup.

### Fixed

* The mesh excludes hidden directories from a node's profile count.

## [0.23.6] - 2026-11-25

### Added

* Dashboard: on a phone, pull the search palette down to close it (a grab
  handle marks it), the counterpart of swiping up from the bottom bar.
* Live view: the tab context menu can close several tabs at once (to the
  left, to the right, or all others), after a confirmation; pinned tabs stay
  open.

### Changed

* Dependencies: `clap` 4.6.10, `psl` 2.1.263.

### Fixed

* A session whose browser process exited on its own (crashed, was killed, or
  quit with its last window) is now stopped within 30 s. Before, it stayed
  listed with its old port and every request to it failed with HTTP 502; a
  client that kept retrying also kept it from ever going idle, so it never
  recovered.

## [0.23.5] - 2026-11-24

### Added

* TUI: recordings play right in the terminal. `Enter`/`p` hands the
  terminal to mpv (kitty graphics, sixel, or truecolor text, whichever the
  terminal can show; `BROWSER_DAEMON_TUI_PLAYER_VO` overrides) until it
  quits; `P` and the menu play in a player window as before.
  `BROWSER_DAEMON_TUI_INLINE_PLAYER=off` makes the window the default.

## [0.23.4] - 2026-11-24

### Added

* The daemon to talk to can come from a file: when neither `--url` nor
  `BROWSER_DAEMON_URL` is given, the CLI and TUI read the first line of
  `~/.config/browser-daemon/url`, then `/etc/browser-daemon/url`, before
  falling back to `http://127.0.0.1:3001`. A new environment variable does
  not reach shells started before it (tmux panes inherit the server's
  environment); a file does.

## [0.23.3] - 2026-11-24

### Fixed

* TUI in tmux: no more resizing of the tmux window at start. The terminal is
  no longer queried for image support inside tmux (tmux sent the query to
  every client of the window, and their replies made another client's size
  win); the image protocol and cell size come from the tmux client viewing
  the pane (kitty, Ghostty, WezTerm, iTerm2, sixel).
* TUI: an unreachable daemon says so and how to point at one (`--url`,
  `BROWSER_DAEMON_URL`) instead of a raw request error.

## [0.23.2] - 2026-11-24

### Changed

* `tabs screenshot|pdf|text|html ID [FILE]`: the target can be given as an
  argument (`-` for stdout). Like curl, screenshots and PDFs go to stdout when
  it is piped or redirected and are never written onto a terminal (at one,
  `-` is refused and the default is `<id>.png|pdf`).
* Completion of tab ids and `--browser` honours the sources and filters
  already typed (`--local`, `--browser`, `--active`, …); `--browser` offers
  browser names only.
* Dependencies: `url` 2.5.9, `psl` 2.1.262, lock file maintenance (crates
  and flake inputs).

### Fixed

* Reading a tab through a browser whose extension predates 0.23.1 failed with
  `Resource temporarily unavailable (os error 11)` after 5 s: such extensions
  are now refused at once with a message saying to update them (the
  extension reports its version), and the CLI waits as long as the server
  does (70 s for content), saying so when it gives up.

## [0.23.1] - 2026-11-24

### Added

* `browser-daemon tabs text|html|screenshot|pdf ID`: a tab's text, HTML, a
  PNG screenshot or a PDF, wherever it lives (local, shared or a Chromium
  session); files go to `<id>.png|pdf` or `-f FILE`. The local tab API
  serves them at `GET /v1/tabs/{id}/content?kind=…` (scopes `tabs:content`,
  `tabs:capture`). Firefox has no PDF API for extensions, so its PDFs are
  the whole page as one image.
* The extension list (`browser-daemon extension list`) is a table like the
  other lists; an unreachable daemon is a one-line error that names
  `--url`/`BROWSER_DAEMON_URL`.

### Changed

* The local tab API includes tabs of private windows when the browser lets
  the extension into them, marked `private` (PRIVATE in `-o wide`); every
  command works on them. Signals still never count them.

## [0.23.0] - 2026-11-24

### Changed

* Lists are kubectl-style tables, colored like kubecolor on a terminal (bold
  header and first column, status words by meaning: green online/running/yes,
  red offline/error/no, yellow pending/paused; off with `NO_COLOR`, when piped
  or on a dumb terminal). `browser-daemon tabs` prints a table (ID, BROWSER,
  TITLE, URL) and takes `-o wide|json|name|tsv`; scripts use `-o tsv`
  (`id<TAB>title<TAB>url`) or `--json`. `local token list` is a table too.
* **Breaking:** `browser-daemon tabs` lists every tab you can reach: this
  machine's browsers (local tab API), browsers paired with the daemon, and the
  daemon's sessions mesh-wide; `--local`, `--shared` and `--sessions` pick
  sources (scripts should use `--local`). `tabs` alone lists. Tab ids are
  `<client>:<tab>` (`gk4-firefox:42`, `<session>:<target>`) instead of
  `a.1.42`; a local tab that is also shared is listed once. The URL filter is
  `--site`; `--browser` takes a client name, a kind or a prefix. The local
  API's ids and `/v1/clients` change accordingly (`name`, `product`).
* `browser-daemon nodes` (the subcommand is optional now) also lists browser
  nodes: this machine's browsers and browsers paired with the daemon (kind
  `browser`, with a TABS column for every node); `nodes --local` lists only
  this machine's browsers, without a daemon. `--json` adds `browsers`.

### Added

* Every command and subcommand answers to an unambiguous prefix of its name:
  `browser-daemon no` is `nodes`, `p ls` is `profile list`; an ambiguous one
  (`t`: `tabs` or `tui`) is an error that names the candidates.
* Tab control: `browser-daemon tabs activate` (alias `focus`), `close` (several
  ids) and `open URL` (this machine's browser, `--browser` to pick one, `--background`).
  A tab is acted on where it lives: this machine's browsers through the local
  API (`POST /v1/tabs/{id}/activate|close`, `POST /v1/tabs/open`; token scope
  `tabs:control`), paired browsers through the daemon, session tabs through
  their node. The node extension runs these commands for the local API; tabs
  of private windows are refused, and only http(s) URLs open. `--json`
  shows `focused_window`.
* `show` everywhere, with `get` as an alias (`tabs get` also answers to
  `show`): new `extension show` (by id or name), `label show` (icon, color and
  what carries it), `profile backup show`; `node show` also shows browser
  nodes (`browser-daemon no get gk4-firefox`, `--local` without a daemon).
* Shell completion of tab ids (with titles) and `--browser` values:
  `browser-daemon completions bash|zsh|fish` now registers clap's dynamic
  completion, which asks `browser-daemon` itself.

### Fixed

* A browser that disconnected no longer keeps its client name from others
  (`ge2-chromium-2` after a short-lived connection); a browser that comes
  back gets its earlier name when it is free.
* Chromium: switching on **Local tab API** for the first time reloads the
  extension once, because Chromium gives its service worker native messaging
  only after a restart (before, the switch stayed without effect until
  Chromium was restarted).

## [0.22.1] - 2026-11-24

### Fixed

* Chromium: the **Local tab API** switch stayed off and could not be clicked
  when the `localApi` policy was set, because a policy cannot grant the native
  messaging permission. It now stays clickable until that permission is
  granted.

## [0.22.0] - 2026-11-24

### Added

* Signals for Home Assistant: the node extension can tell the daemon when a
  tab plays sound (`media`), a meeting is open (`meeting`) or a tab matches an
  own rule (`signalRules` policy), without sending the tabs themselves. Off by
  default (popup **Signals**, `signals` policy). The daemon pushes changes on
  `GET /api/extension/signals/stream` (server-sent events), and the
  integration keeps a binary sensor per signal on each browser's device,
  updated at once instead of with each poll.

## [0.21.0] - 2026-11-23

### Added

* A local tab API ([docs/local-api.md](docs/local-api.md)): local scripts read
  the tabs of your own Firefox and Chromium through `browser-daemon tabs`
  (`list`, `active`, `get`, `windows`, `clients`) or HTTP on a Unix socket,
  every request with a scoped token (`browser-daemon local token`). The node
  extension pushes its tabs to a new native messaging host
  (`dev.pschmitt.browser_daemon_local`, `browser-daemon-native-host`) when
  **Local tab API** is switched on in its popup or the `localApi` policy is
  set; private windows are never sent. `browser-daemon local serve` keeps them
  (socket-activated with the new Home Manager module,
  `homeManagerModules.default`), and `browser-daemon local install` registers
  the host without Nix. Read-only for now; control commands, events and Home
  Assistant signals follow.
* The secret agent discovers the accounts of an account-scoped rbw policy
  through one client certificate.

### Changed

* The Nix `browser-native-host` package also registers the local tab API's
  host for Chromium-based browsers.
* The live view's vault is rbw 2.48.1's.

## [0.20.0] - 2026-11-19

### Added

* The secret agent can use rbw-agent's remote API (rbw 2.47 and later;
  `--rbw-api-url`, `--rbw-api-ca`, `--rbw-api-cert`, `--rbw-api-key`; NixOS
  `secretAgent.rbwApi`) instead of the `rbw` command: logins search, fills with
  custom fields, copies, passkey lookups and signing, the lock state and the
  master-password unlock, each limited to what is granted to its client. It
  then no longer has to run as the vault's user next to rbw-agent.

### Changed

* The live view's vault is rbw 2.47.0's.

## [0.19.0] - 2026-11-18

### Changed

* **Breaking:** ephemeral nodes always get a secret of their own now (the
  `--ephemeral-node-secrets` flag and the NixOS option `ephemeralNodeSecrets`
  are gone). The up command must install `BROWSER_DAEMON_EPHEMERAL_SECRET` as the
  node's cluster secret instead of the cluster secret. `session new
  --ephemeral-node` prints a WebSocket address with a token of the node, and the
  Python client's `create_session(ephemeral_node=True)` returns `node_secret`
  (`node_token` for a viewer).

## [0.18.0] - 2026-11-18

### Added

* Vault access (rbw logins, passkeys and cards) can be switched off per
  session and per node. A session takes `vault: false` at creation
  (`session new --no-vault`, the dashboard's "Vault access" option) or is
  switched later (`POST /api/sessions/{id}/vault`, `session vault ID on|off`,
  the session sheet in the dashboard); a node has the `vault` setting
  (`PATCH /api/settings`, `node set --vault`, the node's settings in the
  dashboard). Either one off is off: the live-view passkey, agent passkey,
  autofill and login routes answer 403, the MCP fill tools get that refusal,
  the passkey hook is not put on the browser and what an agent armed is
  disarmed. A node's `vault_enabled` shows in `/api/mesh/node`. An ephemeral
  node has no vault access unless it is switched on.
* `--ephemeral-node-secrets` (NixOS: `ephemeralNodeSecrets`): each ephemeral node
  gets a secret of its own, derived from the cluster secret and its id, instead
  of the cluster secret. The up command receives it in
  `BROWSER_DAEMON_EPHEMERAL_SECRET` and installs it as the node's cluster secret;
  the coordinator and the MCP server use it for that node, and the create
  responses carry it as `node_secret` (`node_token` for a viewer). A node that
  is compromised then holds nothing that works on the mesh or on another node.
  Off by default: the up command has to be changed first.

### Changed

* An ephemeral node (`--ephemeral-node`) serves its browser and session only:
  no dashboard, live-view, share or extension pages, no `--peer`s, and 404 on
  the mesh's routes (peers, overview, placement, ephemeral nodes, runs,
  profiles, the secret agent's routes, shared browsers). Its settings and
  labels are read-only over the API, so it cannot promote itself (the vault
  switch, a proxy, labels); the dashboard's relay can read them but no longer
  change them. A provider's readiness probe must use `/health`: `/` is gone.

## [0.17.1] - 2026-11-18

### Added

* MCP: `browser_secret_to_file` takes a secret that a page shows (a client
  secret or API key displayed once, a recovery code, a token in a field) into
  a private file without the agent seeing it: one element's value or text,
  optionally cut out with a regular expression, written like
  `browser_export_auth`'s files (`$XDG_RUNTIME_DIR/browser-daemon-mcp/`, mode
  0600, deleted after `minutes`) and masked in all later results. The answer
  gives the path, the length, a short hash and whether `expect_prefix`
  matched, never the value. Open on the sites of `--allow-export`.
* Dashboard: launching a session on a new ephemeral node shows what the node is
  doing (an rworker's BUILD, ACTIVE and so on) with a clock in the launch toast,
  and in the Nodes view while it starts. The last line the up command writes to
  stderr is kept as the node's `progress`; `POST /api/ephemeral/nodes` takes an
  optional `lease_id` to follow a node by. The launch now provisions the node
  and starts the session in two steps, and removes the node again when the
  session cannot be created.
* Dashboard: nodes that provide something carry a badge in the Nodes view:
  rworker for those that provision ephemeral nodes, rbw for the one the vault
  agent runs on (the agent tells the nodes where it runs, `X-Vault-Host`; the
  others say "served by" it). Node info has `vault_agent` and `vault_host`.

### Fixed

* Live view: the settings dialog was pushed off the top of the screen, with
  its close button, and drawn translucent: a selector list meant for the
  dialog's backdrop, heading and close-button form styled the dialog itself
  (since the keyboard-shortcuts dialog). A click outside the settings and
  shortcuts dialogs now closes them too.
* Web UI: the close buttons of dialogs are ghost buttons (a background only on
  hover and keyboard focus, and not right as a dialog opens), and every dialog
  has one in the same place: the live view's last-tab, question, downloads,
  share and notes dialogs and the dashboard's question, prune, merge, record,
  share and public-links dialogs had none. A click outside a dialog closes it
  in both pages, unless something was typed into it.
* Dashboard: the launch toast named the node that was picked before
  "Ephemeral node", and its progress bar restarted its animation on every
  update.
* Browser extension: declares the standard icon sizes (16, 32, 48 and 128 px);
  Chrome showed the toolbar icon on its extensions page.

## [0.17.0] - 2026-11-12

### Added

* Flight recorder: a session can keep its last seconds of video (60 by
  default, up to 300) in memory and save them as an ordinary recording when
  something goes wrong. Video only. `POST /api/sessions/{id}/flight-recorder`,
  `browser-daemon session flight-recorder`, the session sheet, and the MCP's
  `browser_flight_recorder`.
* Human-like input for Chromium clients that ask for it (`human_input=1` on
  `/chromium`, NixOS `humanInput` for a node-wide default, MCP
  `--human-input`): curved mouse paths before clicks, paced typing, and large
  scrolls split into steps.
* MCP: bot walls (Cloudflare, DataDome, PerimeterX, Imperva, Akamai, AWS WAF,
  captcha and block pages) are reported after navigations and clicks; the MCP
  waits up to `--challenge-wait` seconds (15) for them to clear and otherwise
  points to `browser_ask_human`.
* MCP: `browser_network_har` records the page's traffic to a HAR file with
  credentials, cookies and secret-looking parameters redacted.
* MCP: `browser_take_screenshot` is now the censored screenshot: it blacks out
  passwords, card and one-time-code fields, filled inputs and filled vault
  secrets (`censor` picks the categories). The raw Playwright screenshot is
  `browser_take_screenshot_unsafe`. Shared desktop-browser tabs are censored
  unless `browser_shared_command` passes `unsafe: true`. `--censor-screenshots`
  removes the unsafe ways: the unsafe tool is not offered and `unsafe: true` is
  refused.
* MCP: `browser_set_topic` (replaces the `browser-agent-topic` script),
  `browser_live_link`, `browser_recording`, and with `--allow-share`
  `browser_share` and `browser_unshare` for public links. Every own tool has
  full annotations.
* Browser extension: tabs that clients open go to a collapsed "Agents" tab
  group in the background (Firefox 139+), close after 10 minutes idle
  (configurable), show ON/RUN on the toolbar badge, and can be shared or taken
  back from the context menu, a keyboard shortcut or the popup. Shared-tab
  screenshots can be censored (`censor` parameter); censoring fails closed.

### Changed

* Shared-tab screenshots through the MCP are censored by default, which needs
  this version of the browser extension: with an older one they fail with a
  request to update it, unless the agent passes `unsafe: true`.

## [0.16.0] - 2026-11-10

### Changed

* MCP secret and card fills now use the RBW agent's mTLS API, with a separate
  certificate for each vault account and server-side field grants. Saved login
  URI matching and the card merchant and hosted-frame checks remain in place.
  Configure the API URL, CA, client certificates and keys before enabling fills;
  the previous local `--rbw` MCP option has been removed. The live-view secret
  agent and passkeys continue to use the RBW CLI.

## [0.15.8] - 2026-11-09

### Added

* MCP: `browser_fill_card` fills authorized RBW card fields without exposing
  their values. It supports a combined `MM/YY` expiry and checks the exact
  merchant and hosted payment-frame origins before typing, including Chromium
  frames running in a separate process. It never submits the payment.

## [0.15.7] - 2026-11-08

### Added

* Dashboard: **Ctrl+K** (Cmd+K) opens a search over everything: actions (New
  session is preselected), the settings of this browser, sessions, profiles,
  recordings, nodes, labels, pages and the shortcuts themselves. Every row has a
  badge for its kind and the node it lives on, the matching words are marked, and
  a match in something the row does not show (a tab's URL, an agent, notes) is
  spelled out. Tab narrows to one kind. Whatever you type can be opened in a new
  session. On a phone, swipe up from the bottom bar.
* Dashboard: right-click (or long press, Shift+F10) on a session, profile,
  recording, node or label opens its actions as a menu; Shift+right-click keeps
  the browser's menu.
* A keyboard shortcuts cheat-sheet in the dashboard (`?`, or the overflow menu;
  it opens on the current view) and the live view (Alt+H, or its menu).
* Dashboard: Alt+N opens the New session dialog; a double click on New starts a
  session at once, with the defaults and no start page.
* Live view: Alt+Q / Alt+W stop the session (after a confirmation), Alt+D goes
  back to the list of sessions.

### Changed

* Dashboard: the session count in the navigation leaves out real browsers
  (extension nodes); the mascot is back in the header on phones; menus use the
  window's height and stay on screen.
* Extension popup: "Connect a different browser" is now "Switch server", with an
  icon, and "Re-pair" is "Pair again".

## [0.15.6] - 2026-11-08

### Changed

* Live view: while connecting, the mascot sprints over hurdles (it jumps as each
  one reaches it); when something went wrong, the mascot looks sad (worried brows,
  a frown, a tear) instead of the warning sign. Still with reduced motion.

### Fixed

* Firefox: a shared tab behind another tab of its window follows the window's
  size again. Firefox resizes only the tab in front, so after the window was made
  smaller and larger the live view stayed small until the tab was clicked; the
  extension now warms that tab up to its window's size (or, with nobody at that
  window, shows it for a moment) before capturing.

## [0.15.5] - 2026-11-08

### Changed

* Live view, no connection: the message stays put while it retries (the retry
  countdown has its own line, the waits grow from 2.5 s to 30 s), and the tab
  strip, navigation, address bar and toolbars are grayed out and inert until it
  connects. The session chip stays usable.
* Live view, connecting: the mascot dances (it floats with reduced motion), a
  progress bar follows the steps (finding the tab, attaching, setting up the
  page, …), and the step with its time is on a line of its own.

### Added

* Small, springy animations: the nav icon hops when its section opens and counts
  pop when they change; the mascot in the rail waves on hover and hops on a click;
  New's plus turns; session cards float in; empty states float; the favorite star
  pops in and deflates; tiles and the live view's buttons squish when pressed
  (reload turns its arrow). None with reduced motion.
* The mascot in the rail or header always opens the list of sessions (it used to
  reload the page, which reopened the last view).
* Firefox without the companion: a focus ring shows which field or button has
  focus after a click or Tab. A Firefox window in the background draws none, so
  the extension draws its own; it hides while that window itself has focus.
* Live view: **Alt+L** focuses the address bar (like Ctrl+L in a browser, which
  can go to the page).

## [0.15.4] - 2026-11-08

### Changed

* The recording player follows the app's design and theme: its bars use the
  app's surfaces, controls are 44px with a round play button, the timeline is
  easier to grab, and phones get two rows of controls.
* Kept recordings are now **favorites**, marked with a star instead of a pin, in
  the dashboard, the TUI (`K`) and the CLI (`recording favorite|unfavorite`, alias
  `fav`; `keep` and `unkeep` still work). The API field stays `keep`.

### Added

* A star button next to the recordings search shows only the favorites
  (remembered in the browser).
* Sessions get a **+** next to the ⋯ menu, like the other sections.
* Pinch to zoom in the recording player: two fingers zoom (up to 6×) and pan the
  picture only, not the page or the controls; one finger pans while zoomed; a double
  tap or the zoom pill goes back. Ctrl+wheel and a trackpad pinch zoom at the pointer.
* One **New** for everything: a session, a profile, a browser, a daemon, an
  ephemeral node or a label. On wide screens it is an entry of the rail, under the
  app's icon at the top; on phones the large button in the bottom bar opens it.

### Fixed

* Firefox: clicks in the live view land where you click on a zoomed page
  (Ctrl++, a site's remembered zoom or display scaling). The capture shows the page at its zoom,
  and input now maps back to the page's own coordinates; before, they landed off
  by the zoom factor, missing buttons such as OpsGenie's modal close.
* Firefox without the companion: a click whose press and release land a few
  pixels apart (normal through the live view's scaled picture) is a click again,
  not a tiny drag that clicked nothing. Like a browser, the click goes to the
  element both were on; text is selected only by a real drag.

## [0.15.3] - 2026-11-08

### Added

* A Settings sheet for this browser (the rail's last entry; on phones in the ⋯
  menu): theme, session card layout, the search engine, the live view's defaults
  (screen mode, picture, image quality, touches, sound), links to the engine
  defaults and labels, public links, installing the app and About. The ⋯ menu
  keeps the section's actions, Settings, Public links and Refresh.

### Changed

* Session cards show their details on the picture by default; the other two
  layouts stay available in Settings.

## [0.15.2] - 2026-11-08

### Fixed

* Setting a file on an input through CDP (Playwright's `setInputFiles`, the MCP's
  `browser_file_upload`) works for files up to Playwright's 50 MB: the CDP routes
  took messages of at most 64 MB and frames of 16 MB, so a larger file dropped the
  connection (Playwright: "Cannot read properties of undefined (reading 'url')")
  and ended a non-persistent session with its tabs. They now take 256 MB.

### Changed

* The Nodes view groups daemons, ephemeral nodes and browsers (through the
  extension), each a list of rows: an avatar with a status dot, the name, its
  labels and one line of facts, and one button (new session, or take over).
  Offline ones come last, dimmed. A row opens a sheet with the address, version,
  engines, settings and the rest; a version differing from the other nodes is
  flagged on the row.
* Every dropdown and every row of choice buttons in the dashboard (node, engine,
  screen, size, proxy, appearance, idle stop, lifetimes, profile copies, link
  expiry, node and engine settings) is a dropdown in the style of the profile
  picker: an icon, a label and a detail, opening a menu (a sheet on phones).
* Menus share one style: 15px rows, 44px tall, 20px icons. The Labels filter sits
  next to the search field (an icon on phones); selecting recordings has its own
  icon.
* Session cards lift and glow on hover, and keep one line of facts (who drives
  it, labels, indicators) so cards line up. Three layouts can be tried under
  **Card style** in the ⋯ menu: picture then details, details on the picture,
  and compact tiles.
* Profiles and Nodes have a search field like Sessions and Recordings (always
  shown now), with the Labels button beside it; the label filter applies to
  ephemeral nodes and browsers too, which have no labels.
* A menu only reserves a column for check marks when one of its rows is checked.

## [0.15.1] - 2026-11-08

### Fixed

* `browser-daemon mcp` lists the page tools (`browser_navigate`, `browser_snapshot`,
  `browser_click`, …) even when the browser tools could not start yet: it lists
  them as they were last seen (kept in `~/.cache/browser-daemon/mcp-tools.json`),
  a call starts the browser, and it retries in the background. It now sends
  `notifications/tools/list_changed` when the list changes (after a retry, a
  `browser_use` or a first page tool call), as its `listChanged` capability
  promised; before, a session whose first listing failed never got page tools.

### Added

* `browser-daemon session url --token` puts a token in the URL (`&auth=`) for clients
  on another host that cannot send the `X-Browser-Cluster-Secret` header; without it
  the command says that the URL needs one of the two.

## [0.15.0] - 2026-11-07

### Changed

* The web UI is built for phones first. The dashboard has a bar at the bottom
  (a rail on the left on wide screens) with Sessions, Profiles, Recordings and
  Mesh (nodes, engines and labels) and a large New button; the stat cards are a
  line under each section's title. A session, profile or recording opens a sheet
  (a side panel on wide screens) with its main action, frequent actions as tiles
  and the rest as rows that show their value; menus are sheets on touch screens.
  Recordings are selected with a long press, with their actions in a bar at the
  bottom. `#profiles`, `#nodes`, `#engines`, `#labels` and `#mesh` open their
  section; the old `#settings` opens Profiles.
* The live view on a phone has one row at the top (a session switcher, and the
  address with the tab count) and a toolbar at the bottom: Back, Forward, Keys,
  Tabs, Session. Its session menu, settings dialog and profile menu are one
  session sheet; Copy and Paste work without the keyboard; the tabs are a grid of
  previews with the owning agent on each; the keys row has Ctrl and arrows.
* The public share page has the app's colours and theme, two-finger zoom on the
  live picture, and in-page confirmations instead of the browser's dialogs.
* Touch targets are 44px or larger throughout.
* The New session dialog asks two things: the start page and the profile. A
  profile brings its own node and engine (one field that opens the profiles of
  every node and engine, running first); the engine is only asked for a
  throwaway session or a new profile. Everything else is under Options, whose
  closed line says where it runs and what differs from the defaults; the rarely
  used settings sit under More inside it, and custom sizes behind Custom.
* "Ephemeral node" names what was a dedicated or short-lived node or worker in the
  dashboard; in New session it is one more choice next to the nodes. The session
  switch that was called Ephemeral is now "Stop with the last client". The start
  page field looks like an address bar, and every option has an icon.

## [0.14.0] - 2026-11-07

### Added

* Labels on nodes, profiles, sessions and recordings, replacing profile-only
  labels and node groups (`--node-group`, `nodeGroups`, `groups` in settings and
  the API, and the placement `group` keep working as aliases). A **Labels** tab
  lists the labels, renames and deletes them on the whole mesh (a deleted label
  comes off every node, profile, session and recording, also on nodes that were
  away), and gives each an icon (any Material Design Icons icon, a Simple Icons brand logo, or an image) and a color. A
  **Labels** button next to the tabs filters sessions, profiles, recordings and
  nodes by label. `browser-daemon label ls|set|rm|add|remove`,
  `PUT /api/item-labels/<kind>/<id>`, `PUT|DELETE /api/labels/<name>`; a session
  of a profile starts with its labels; `browser_use` takes `label` and
  `browser_status` lists labels.

### Fixed

* Placement of a named profile no longer fails because an unrelated node is
  down. Each node remembers the profiles its peers had (`peer-profiles.json`), so
  only a profile that a down node had still fails, and a restarting node cannot
  lead to a new, empty copy. Other profiles can be found and created as usual.
* `/api/peers/{node}/...` also forwards arming passkeys and the login of a
  session, so that sign-ins work for a browser on another node, and setting or
  removing a profile's picture.
* Home Assistant integration: `async_get_client()` and `async_get_coordinator()`
  return nothing for an unavailable `entry_id` instead of another entry's.

## [0.13.1] - 2026-11-06

### Fixed

* Username-first logins ignore password decoys marked `aria-hidden` or inside
  inert elements. Generic login sends Enter's carriage-return text so Chromium
  submits username, password and one-time-code forms.

## [0.13.0] - 2026-11-05

### Added

* Node groups: repeat `--node-group` or set NixOS `nodeGroups` to advertise
  placement labels. Mesh inventory and MCP status include each node's groups.
* `POST /api/mesh/placement` selects a node by profile, node, group and engine.
  Idle persistent profiles move to the selected node without overwriting an
  existing copy. Active profiles that need moving, duplicate copies and
  incomplete profile inventories are refused; groups never fall back outside
  their membership.
* MCP `browser_use` accepts `group` and moves idle profiles when a destination
  node is requested. The Python client exposes `place_browser()` and group-aware
  `create_session()`, including explicit first-use profile creation.

## [0.12.3] - 2026-11-05

### Added

* Log in to a tab that is already open: `POST /api/sessions/{id}/login` (and
  `login()` in the Python client) fills a username, a password and an optional
  one-time code, only on the origins you allow, and says whether it worked
  (`authenticated`, `needs_totp`, `needs_interaction`, `failed`, `unknown`). It needs
  the cluster secret and returns no page text.
* Home Assistant: the browsers of the extension show up as devices, with an online
  sensor, the number of shared tabs, their version, and a picture of the tab in
  front. Every node has a picture of its latest session. The counters (nodes,
  sessions, profiles, recordings, storage) list what they count in their
  attributes, and every device shows its version and revision. Mesh, nodes and
  browsers are service devices. New services `browser_daemon.login` and
  `browser_daemon.set_idle_timeout`.
* The dashboard marks a session that Playwright steers with a Playwright badge, and
  "Agents only" keeps it, also when it is an integration (Home Assistant's workers).

### Changed

* The extension's vault fill masks the one-time code it types when the daemon asks
  for it, as the new login API does.

## [0.12.2] - 2026-11-04

### Changed

* Hermes sessions show Nous Research's real Hermes Agent mark instead of a placeholder.
  A client that names itself with `agent=` in the CDP URL counts as an agent even when
  its WebSocket library is not Playwright or Puppeteer.

## [0.12.1] - 2026-11-04

### Fixed

* Signing in to Google with a passkey from the vault failed with "No passkey: Bad
  challenge": Google's WebAuthn challenge is longer than the 1024 characters the
  secret agent took. It takes up to 16 KiB now.

## [0.12.0] - 2026-11-01

### Changed

* Connecting the browser extension is one step: type the daemon's URL and click
  **Connect**. The daemon is added to the allowed daemons (unless an
  administrator's policy lists the daemons, in which case it must already be
  there), the dashboard opens and pairs this browser as soon as you are signed in,
  and the click in the popup stands for the approval. Pairing started from the
  dashboard itself, or with a code, still asks for approval in the extension.

## [0.11.1] - 2026-11-01

### Fixed

* The extension's popup failed to load on Firefox for Android ("Type error for
  parameter permissions"): Android has no history or bookmarks, so asking for those
  permissions throws. The address-suggestions switch is hidden there, and the
  `commands` and `menus` events Android lacks no longer stop the extension at start.
* The Python client reaches PyPI again: the 0.11.0 publish was refused because the
  trusted publisher on PyPI was still bound to the retired `python-client.yaml`.
  It is bound to the release workflow now, whose `python` job publishes (0.11.0
  was published by rerunning that job).

## [0.11.0] - 2026-11-01

### Fixed

* A new tab opened from the handover page's tab bar no longer shows the previous
  tab's address when the address bar loses focus: a late answer for the old tab was
  written over the new one, and a blank tab never cleared the remembered address.
* Page titles with `&`, `<`, quotes and the like showed escaped in the dashboard
  and live views (`Nix &amp; NixOS`): Chromium's target list HTML-escapes titles
  for its inspector, and the daemon passed that on. They are decoded once where
  they come in.

### Added

* A node can serve a SOCKS5 proxy (`--socks-listen`, `services.browser-daemon.socksProxy`)
  that other nodes use as an upstream: connections leave from its network. The
  peers find it by themselves (it is in the node info) and offer it as the proxy
  `node:<name>`, logged in with a login derived from the cluster secret; the list
  follows the mesh. Clients
  are limited by network (`--socks-allow`) and/or a login (`--socks-credentials-file`,
  RFC 1929), and destinations like a session's relay's. Upstream proxy URLs can now
  carry a login (SOCKS5 user/password, HTTP Basic), and a proxy's URL can be kept in
  a file (`url_file`, NixOS `urlFile`) so a sops-nix or agenix secret stays out of the Nix store.
* A node can serve an HTTP proxy (`--http-proxy-listen`, `services.browser-daemon.httpProxy`)
  for the browsers of paired extensions. The extension's popup gets **Route this
  browser through**: the proxies of the node (its `proxies`, the peers' `node:<name>`,
  or the node's own network); the daemon hands the extension the login (derived
  from the cluster secret) and the list over its connection. Routing lasts while
  connected, local and private networks stay direct, a proxy that is down fails
  instead of going direct. On Firefox, a tab's right-click menu picks the proxy
  of that tab (over SOCKS5 on the same port, the proxy named in the login's user)
  and shares or unshares the tab, and the popup shows the proxy of the tab in
  front in a card, while the toolbar icon gets a purple dot with an arrow. A tab's pick is kept on
  the tab (Firefox's session store), so it survives a restart. The extension asks for the optional `proxy` permission
  (Chromium also `webRequest`, `webRequestAuthProvider`) when a proxy is picked.
* The Home Assistant integration (`custom_components/browser_daemon`, HACS) now
  lives in this repository and is released with the daemon, under its version.
  It gains `browser_daemon.run` (a Playwright script or steps, with the result as
  the action's response) and a reconfigure step for the URL and cluster secret,
  which runs need.
* The flake's overlay adds `python3Packages.browser-daemon-client` (any Python
  of the package set), next to `packages.browser-daemon-client`.

## [0.10.0] - 2026-10-31

### Changed

* The Python client (`browser-daemon-client`) now has the daemon's version and is
  published to PyPI by the same release (`vX.Y.Z` tag), starting with 0.10.0.

### Added

* Extensions: the toolbar `badge` message takes a `tone`, `icon` swaps the
  button's picture (a PNG data URL), manifests can declare `shortcuts` that the
  view catches (before the page gets them) and sends to the toolbar frame, and
  the frame hears the rbw version of the node's secret agent (`rbw` message) to
  warn about a mismatch. A `logins` request may carry the master password to
  unlock with (`rbw unlock --stdin` on the node, never logged; refused in
  shared tabs and publicly shared sessions). Needed by rbw 2.37.0's vault bundle:
  deploy this before it.

* `POST /api/run` runs a Playwright script or a list of steps (goto, click,
  fill, wait, text, screenshot, ...) in a profile's browser, a session or a
  throwaway browser, and answers with the result, so clients such as Home
  Assistant integrations need no Playwright of their own. Runs are forwarded
  to the node that has the profile, need the cluster secret, and each runs in a
  Node.js process under Node's permission model. Off unless the node has
  `--run-node` and `--playwright-core` (NixOS: `run.enable`). See
  [docs/run.md](docs/run.md).
* `browser-daemon-client`, an async Python client with nothing but `aiohttp`
  (`python/`, the flake's `packages.browser-daemon-client`): runs, sessions,
  tabs and a page's login, for Home Assistant integrations and scripts.
* `/api/peers/{node}/...` also forwards the session list, a session, a node's
  tabs (`/json/list`) and a page's login (`POST /api/pages/{id}/auth`), so a
  client can reach every node through one.

## [0.9.7] - 2026-10-31

### Fixed

* Apply requested `idle_timeout_minutes` when attaching to an existing profile session so sessions auto-expire as intended.

## [0.9.6] - 2026-10-31

### Changed

* The fake passkey credential, the platform-authenticator answers and the
  rules that find a login's username, password and one-time-code inputs now
  come from rbw's extension (`vendor/rbw`, see `tools/sync-rbw-shared.sh`)
  instead of copies here. The vault fill therefore skips search boxes and
  API-key fields and no longer fills a page with several password fields.

## [0.9.5] - 2026-10-31

### Changed

* Chromium sessions carry the passkey hook from the start, on every page, so
  sites such as GitHub no longer warn of "partial passkey support" when the
  sign-in page loads before `browser_passkey` is called. Signing is still only
  possible while a session is armed.
* Vault autofill leaves the username and the TOTP code unmasked; the password
  stays masked.

## [0.9.4] - 2026-10-31

### Fixed

* Passkey hooks (agent passkeys, the live view and the node extension): the
  credential handed to the page has a writable `toJSON`, so sites that assign
  it (GitHub) no longer end the sign-in with a TypeError.

## [0.9.3] - 2026-10-30

### Added

* Tab ownership logo and hover card in the live view: tabs owned by automation clients (Antigravity, Codex, Claude, Gemini, etc.) display the agent's logo on the tab instead of a generic dot. Hovering a tab displays a rich tab-specific card with agent ownership details (topic, conversation, origin, directory), status indicators, and quick actions, freeing up space in the tab bar.

### Changed

* Cached extension-backed browser nodes in local storage and queried the local daemon immediately on dashboard load, eliminating the blank session list delay while discovering peers.

## [0.9.2] - 2026-10-29

### Fixed

* Shared browser channels enforce their limit under concurrent connections, and client presence updates are delivered reliably.
* Unreadable node settings now stop startup instead of silently using defaults. MCP tool discovery rejects repeated or excessive pagination.

### Changed

* Split CLI definitions, terminal rendering, recording playback, and extension favicon handling into smaller modules.

## [0.9.1] - 2026-10-29

### Changed

* The browser extension adds icons to Settings rows and Advanced section headers, makes daemon URLs clickable, lets each tab row toggle sharing, removes the green background from shared tabs, improves connection history, and provides animated feedback for copy actions.
* The app favicon uses the standalone mascot artwork without the purple tile background.

## [0.9.0] - 2026-10-29

### Added

* The daemon tracks which agent owns which browser tab. The dashboard and the handoff page show each client's tab count and a tab's owner, the profile chip follows the selected tab's owner, and session details have more information.

### Fixed

* `browser_use profile=…` answered "No profile" when the node holding the profile was too slow for the overview's poll (it listed the node as online with no profiles). It checks the nodes' profile counts, asks again (twice) when a node's list is short, and names those nodes in the error if the profile is still missing. `browser_status` warns the same way when a node's profile list is short.

### Changed

* New logo: the winking mascot replaces the browser-window devil, with a vector master in `assets/mascot.svg`. The extension's toolbar icon shows the state: gray when offline, a purple "?" when a dashboard asks to pair, an orange dot while a viewer watches, a red dot while it may control, and a red "!" after a failure.
* `browser_export_auth` lists all of the page's storage keys, not the first 60; `storage_filter` narrows the list.
* `browser_export_auth` writes a `Cookie:` header by default (`format: header`, for `curl -H @FILE`): curl 8.22 ignores the cookies of jar files it reads.

## [0.8.0] - 2026-10-29

### Added

* `browser-daemon mcp` has `browser_export_auth` and `browser_fetch` (with `--allow-export`): a page's cookies (HttpOnly too) and storage values go to a private, short-lived file for the agent's tools, or into one HTTP request, without reaching the agent; masked in later results. Works on sessions' pages (Chromium and Firefox) and on shared browsers' tabs with control. Node routes `POST /api/pages/{id}/auth` and `POST /api/extension/nodes/{id}/tabs/{tab}/auth`.
* The browser extension answers the daemon's `authExport`; the Firefox extension asks for the `cookies` permission for it.

## [0.7.1] - 2026-10-29

### Fixed

* The secret agent refused passkey challenges and credential ids longer than 128 characters ("Bad challenge"), which Microsoft's sign-in sends; it takes up to 1024 now. Values starting with a dash reach `rbw passkey assert` as `--challenge=…`/`--allow=…`, and the entry after `--`.

## [0.7.0] - 2026-10-29

### Added

* `browser-daemon mcp` has `browser_passkey` (with `--allow-passkey`): it arms the agent's Chromium session so the secret agent signs its passkey sign-ins on the allowed sites, also across origins and on page load (`POST /api/sessions/{id}/agent-passkey`).
* `browser-daemon mcp` has `browser_ask_human` (with `--ask-human-cmd`): it runs a program with a link to the live view of the agent's own page, for CAPTCHAs, approvals and other steps only a person may do.
* WebM exports support concise mode (`--concise`, `?mode=concise`, `/export-concise.webm`), capping still periods at 5 seconds and slicing audio to match.
* The dashboard recording and player menus offer both Concise and Raw WebM downloads.

### Fixed

* Concise recording playback in the dashboard and public share views adjusts total playtime and the progress indicator to reflect concise durations, advancing continuously across capped intervals and reaching the end of the timeline.

## [0.6.2] - 2026-10-24

### Changed

* The signed browser extension packages are no longer committed to the
  repository: they are release assets, and the Nix package fetches them by the
  hash pinned in `browser/packages/metadata.json`.
* Updated the `psl` and `uuid` dependencies.

## [0.6.1] - 2026-10-24

### Changed

* The vault in the live view follows rbw 2.31.2: the new ninja crab logo,
  duplicate, archive/trash notices and status pills, and an "All items" view
  that includes archived and trashed items.

## [0.6.0] - 2026-10-24

### Added

* The vault popover copies a login's password (else its one-time code, else
  the username) to the clipboard of the device viewing, and its menu copies the
  username, password or TOTP. The value goes agent → node (handed out once) →
  live view → clipboard; the extension's frame never sees it.
* Extensions can show sites' favicons (the `favicon` request: the node fetches
  them) and know their version (`init`); a passkey prompt can let the browser
  ask its own way ("Use another authenticator").

### Changed

* The secret agent leaves finding logins to rbw: `rbw search --url <page>`
  (rbw 2.30 and later) lists the logins saved for the page by rbw's URI
  matching, the one its browser extension uses, and searches; a fill checks
  the entry with it too. Its own vault index and matcher are gone. The node
  passes the page's address (without query and fragment) along, so scheme,
  port and path count, and with several rbw accounts the agent fills from the
  right one.

### Fixed

* Passkeys in Chromium sessions failed for passkeys without a counter while
  rbw's `passkeyCounter` is off ("inject would start one"): the live view now
  has rbw sign the page's challenge in every browser, as it did in Firefox and
  shared browsers, instead of putting the passkey into Chromium's virtual
  authenticator.
* The vault listed every login of the site's registrable domain as suggested
  (50 for `auth.brkn.lol`), and an index built while rbw was locked made every
  lookup and search come back empty until rbw next synced.

## [0.5.0] - 2026-10-24

### Added

* Live-view extensions: the vault's toolbar button, popover and passkey prompt
  are now a bundle the live view runs in sandboxed frames and talks to by
  message (`docs/extensions.md`), loaded with `--extension-dir` (NixOS:
  `liveViewExtensions`).

### Changed

* The vault's UI comes from rbw (`browser/browser-daemon` there), in the rbw
  extension's current look, through the `rbw` flake input, now a flake
  (`packages.rbw-extension`, the NixOS module's default). browser-daemon keeps
  no rbw styles or icons of its own: `just rbw-theme` and the `rbw-theme` flake
  check are gone. Without an extension the live view has no vault button.
  The `rbw` input follows rbw's `release` branch (2.29.0 brings the bundle; its
  fills confirm in place like the rbw popup's).

## [0.4.3] - 2026-10-23

### Fixed

* The browser extension detaches its debugger before a shared tab navigates to
  a protected page, clearing automation overrides and request interception.
* Profile imports validate archives before extraction and enforce expanded-size,
  entry-count, metadata-size and time limits. Sparse files are refused.

## [0.4.2] - 2026-10-23

### Added

* Live-view tabs close from a hover button and have Reload, Pin and Close menus,
  including managed sessions. Profile pictures appear in the profile menu, top
  bar and session menu, and Escape closes the tab chooser and local dialogs.

* The extension offers **Re-pair** for a remembered browser, reusing its
  configured daemon, and the pairing button is now called **Pair**. Popup
  buttons have icons, and **Forget this browser** stays disabled while
  disconnected.

## [0.4.1] - 2026-10-23

### Added

* Firefox without the native companion supports basic text editing, hover,
  backward focus traversal and input in accessible embedded frames. Live views
  identify DOM control and show capture failures with a retry action.

* Seeking into an unloaded recording fetches a bounded window around that
  timestamp immediately. Dashboard downloads pause for the foreground request
  and resume afterward; new seeks cancel stale requests. Public links support
  the same window fetching with sanitized addresses.

* Recording players can copy links at the current timestamp, preserving playback
  mode and using original recording seconds in both dashboard and public links.

* `GET /api/recordings/vacuum` lists what the retention policy would remove
  now, without removing it; the cleanup's answer names the recordings too
  (`ids`).

### Changed

* Browser sharing excludes additional loopback spellings and daemon aliases.
  Chromium automation uses an explicit method allowlist and refuses executable
  initialization and reload scripts while retaining Playwright utility worlds.
* Firefox viewers share one capture loop per tab. Pairing accurately describes
  automatic tab and sound sharing, and setup works when opened in a browser tab.

* Recording players keep the original timeline and fixed total duration in both
  playback modes, so the duration and seek bar no longer grow as frames load.

* Handover returns to a popup's opener when it closes, keeping the picture visible
  while switching instead of flashing a session-disconnected error.

* Recording playback defaults to Concise in the dashboard and public links: still
  periods are capped at five seconds. Switch to Raw for the original timing.
  The seek bar follows the selected mode; stored recordings and downloads stay raw.

* Dashboard: "Stop all" is now "Prune sessions", and its dialog shows the
  sessions it stops as their cards, which work there as in the grid.
* Dashboard: "Clean up" is now "Prune recordings", and its dialog lists the
  recordings the retention policy removes before it does.
* Dashboard: sessions are listed newest first; agent-driven ones are no
  longer pinned to the top.
* Dashboard: the recordings list selects all with a checkbox in its header
  (the button stays on phones, which have no header).

## [0.4.0] - 2026-10-22

### Added

* `services.browser-daemon.secretAgent` runs the secret agent from the NixOS
  module, as a system service for the vault's `user` (off by default). It
  gets the cluster secret as a systemd credential, so that user need not be
  able to read the file, and serves this host's node unless `nodes` says
  otherwise. It doesn't need the node itself (`enable`).
* `docs/rbw.md`: how the live view, the secret agent, the MCP server and rbw
  work together, what is checked where, and how the vault's styles follow rbw.

### Changed

* `browser-daemon passkey-helper` is now `browser-daemon secret-agent`: it
  serves the whole vault of the live views (logins as well as passkeys). Its
  routes moved from `/api/passkey-helper/*` to `/api/secret-agent/*`, and
  helpers that predate passkey lookups or autofill are no longer handled. Nodes
  and agents must be updated together; there is no alias for the old name.

* Node cards in the Nodes view are compact: "New session" (or "Take over")
  and "Settings" are buttons in the card header, the stats are one inline
  strip with a capacity bar under the sessions, and uptime drops the seconds
  once a node is a minute old. The per-card "Filter" buttons are gone.
* The session count badge on the tab icon is red instead of green.
* The live view's vault popover and passkey dialog follow the rbw
  extension's new look: its violet palette, shield icon, uppercase section
  headings with counts and rounder login cards with key icons. The palette
  and icon now come from rbw's `theme.css` through the new `rbw` flake input:
  `just rbw-theme` restyles the live view after a bump, and `nix flake check`
  fails while `handoff.html` and the locked rbw differ.
* Taking over a session an agent is driving shows who: the agent, its topic,
  machine, project and how long it has been connected. The take-over icon is
  used on every take-over button, toasts included.
* Public sessions stand out with a full border, glow and top bar. The clock,
  shield and control indicators sit next to the session name, and "Control
  allowed" / "View only" is an icon with a tooltip.
* A browser connected through the extension is labelled "Real browser" instead of
  "Shared browser".
* The session menu is shorter: auto-stop and proxy moved into a "Settings…"
  dialog, and "New tab…" is gone.

## [0.3.27] - 2026-10-22

### Changed

* The Nodes view has a single "Add node" button that opens one dialog with
  Browser and Daemon tabs. The pairing step no longer repeats the remote
  control and key expiry choices, which the extension popup asks for. The
  dialog closes once the browser connects, and newly connected browsers are
  announced with a toast and highlighted.
* The offline cleanup button is labelled "Prune nodes" and its confirmation
  lists the nodes it will remove.

### Fixed

* A remembered browser is retried every minute until it reconnects, also after
  a daemon restart or a rejected allowlist check.

## [0.3.26] - 2026-10-22

### Added

* Daemon peers have a separate entry point from browser extension pairing.
* The Nodes view can remove all offline daemon peers and disconnected browsers
  in one confirmed cleanup action.

### Changed

* Follow focus is disabled by default for newly connected browsers.
* Firefox's toolbar icon fills its slot more clearly, and the dashboard shows
  the companion warning as a hoverable icon beside the browser status badges.
* Handoff notifications show a leading icon for clipboard, navigation, files,
  keyboard, passkey, success, and error messages.

### Fixed

* Firefox remote input now forwards hover, click counts, modifiers, and
  pointer-positioned scrolling. Extension-only sessions can select page text,
  select words on double-click, and dispatch page context-menu events when
  trusted input is unavailable. Copying a remote selection also works without
  the Firefox companion.

## [0.3.25] - 2026-10-21

### Changed

* Firefox shows the remembered-connection failure in the popup and distinguishes
  a different extension installation from a missing daemon permission. Errors
  remain visible until dismissed, and failed origin discovery retries.
* The toolbar uses a clear red dot while offline and a separate pulsing client
  indicator while a remote client is connected.

## [0.3.24] - 2026-10-21

### Added

* Managed extensions can discover daemon origins from a configured server,
  with updates pushed over their existing WebSocket connection.

### Changed

* Extension-backed tabs send the browser's exact favicons to handoff, including
  private URLs, in bounded batches.

## [0.3.23] - 2026-10-21

### Changed

* The allowed-daemon list uses themed rows with per-daemon add and remove
  controls instead of a plain text area.
* The Firefox companion status uses the same pill styling as the browser
  connection status.
* Removed the redundant **Open in a tab** button from the popup.

## [0.3.22] - 2026-10-21

### Changed

* Firefox pairs with its native companion automatically, and disconnecting the
  companion no longer stops browser sharing. The popup reconnect flow is clearer
  when a browser was previously paired.
* Handoff settings now group browser, input, view, audio, and picture controls
  under their own headings.

### Fixed

* Firefox extension-only sessions now insert typed characters at the caret or
  replace the selection instead of replacing the entire field value.
* Firefox companion grant updates defer discarded tabs until they have a
  browsing context, keeping the other shared tabs connected.
* Automatic and manual Firefox companion startup share one connection attempt.

## [0.3.21] - 2026-10-21

### Changed

* Firefox installs the node's native messaging, history, bookmarks, and file
  transfer API permissions as required permissions. The popup checks existing
  grants before asking for optional permissions, preserving Chromium behavior.
* The Firefox toolbar draws a pulsing red client mark and a separate offline
  mark in the same top-right icon style as rbw.

## [0.3.20] - 2026-10-21

### Changed

* Handoff and the dashboard warn when a Firefox browser is missing its native
  companion. Firefox's fallback input now dispatches pointer and mouse press
  and release events before activating a target.
* The handoff page and Firefox extension share one Follow in the browser setting.
* The handoff tab strip shows labels for unpinned tabs and favicons only for
  pinned tabs. The tab context menu can reload and close tabs, with an icon for
  each action.

## [0.3.19] - 2026-10-21

### Changed

* Handoff tab strips show the browser's real favicon and no longer crowd each
  tab with a pin icon. Right-click a controllable extension tab to pin or unpin
  it; pinned state is labeled in the Tabs list.

### Fixed

* The connected toolbar indicator is a visible red dot, not a thin badge bar.
* Address suggestions in extension-backed sessions query the browser's history
  and bookmarks instead of the managed-session history endpoint.

## [0.3.18] - 2026-10-21

### Added

* Extension-backed tabs in the handoff view can be reordered by dragging and
  pinned or unpinned. Existing pinned state is shown in the tab strip.
* Handoff notifications can be dismissed and wrap to two lines. Opening the
  Tabs view focuses its search field.

### Changed

* The extension toolbar shows a red dot while a connected client is using the
  browser. The popup tab list has a chevron, and **Sharing settings** is now
  **Settings**.

### Fixed

* Selecting a discarded Firefox tab through remote control wakes and loads it.

## [0.3.17] - 2026-10-21

### Added

* Extension-backed browser sessions can suggest destinations from browser
  history and bookmarks on the handoff page. The owner must enable address
  suggestions and grant the optional browser permissions.

### Changed

* The tab picker is now called **Tabs** and includes a title and URL search.

### Fixed

* Firefox extension-backed sessions can complete passkey requests through the
  live view, including when a page replaces the WebAuthn handler after load.
* Remote clicks reach controls inside nested shadow roots, including complex
  Home Assistant and Argo CD interfaces.

## [0.3.16] - 2026-10-21

### Added

* Vault fills also fill linked custom fields that stand for the login's
  username or password (needs rbw 2.22.13 or later, which reports the link).

## [0.3.15] - 2026-10-21

### Added

* Vault fills also fill the entry's text custom fields, as the rbw extension
  does: an input whose id or name is the field's name, else one whose
  autocomplete, aria-label, placeholder or label matches it. Hidden, boolean and
  linked fields are never filled.

### Changed

* Ctrl+wheel zoom in the handoff view: a mouse wheel notch is a gentle, eased
  step instead of a jump between a few levels (a touchpad pinch still follows
  one to one); Ctrl+plus/minus are eased too.
* The handoff view follows the tab a dropped file opens when the page has no
  drop handler.

## [0.3.14] - 2026-10-20

### Changed

* Extension popup: the connected status control disconnects; tab and sharing
  options start collapsed, Follow focus is renamed, and dashboard navigation
  is clearer.
* Handoff settings now live in a dialog opened from the overflow menu. The
  recorder control starts recording, new blank tabs switch into view at once,
  and extension-backed sessions appear in the session picker.
* File drops preserve the pointer coordinates and dispatch to the selected
  page element.

## [0.3.13] - 2026-10-20

### Added

* Extension handoff views support file uploads, file drag-and-drop and shared
  downloads, including page-generated files. Enable **File transfer** in the
  owner’s extension; a control grant and site access are required.
* File transfers accept up to **1 GiB per file**. Regular handoff uploads use
  the same limit. Extension transfer buffers are capped at 2 GiB in total.

* Extension sessions support public links with owner permission, revocation,
  optional control, URL navigation, and all shared tabs. Live public views play
  session audio unless the owner disables it.
* Desktop viewers support Ctrl+plus/minus and Ctrl+wheel zoom, Ctrl+0 reset,
  and drag-to-pan in view-only mode.

### Fixed

* Shared sound is enabled by default unless the owner saved an off setting.
  Installation/update requests the site access required for media capture.
* Public capture uses the visible viewport without a scaled document clip,
  preventing gray captures and flashing in concurrent handoff views.
* Overflow menus scroll within small windows. Picture quality has a separate
  Auto checkbox; manual quality supports the full range through 100.
* Share actions use an Android-style connected-dots icon.
* A real stereo-media smoke check covers view-only playback and owner revocation.

## [0.3.12] - 2026-10-20

### Added

* Extension live views can play audio/video media sound from the viewed tab,
  including permitted embedded frames. Enable **Share sound** in the owner’s
  extension. View-only clients can listen; capture stops when sharing or the
  last listener ends. Standalone Web Audio and protected media are not captured.
* Extension-backed nodes and sessions carry an **Addon** badge with a puzzle icon.

### Changed

* The live view’s vault and passkey dialogs follow the rbw extension’s neutral
  palette, branded header, search and account cards, with a compact layout
  for phones and clear locked, loading and empty states.

## [0.3.11] - 2026-10-20

### Fixed

* Live-view passkey requests keep reaching the view when rbw or another
  extension replaces the WebAuthn handler after the page loads. The provider
  remains the fallback when the view is absent or chooses the browser.

## [0.3.10] - 2026-10-20

### Added

* Playwright and other CDP clients drive a shared Chromium browser:
  `connectOverCDP("https://<daemon>/api/extension/nodes/<id>")`. Its tabs
  shared with control are the pages; `newPage()` opens a tab. Other sites'
  cookies, downloads and the owner's files stay out of reach, and what a
  client set in a tab is undone when it disconnects.
* Shared browsers: passkeys offered in a login field's suggestions
  (conditional mediation) appear as a "Sign in with a passkey" button in the
  live view, instead of in a dropdown on the owner's screen.
* Live view: "Reopen closed tab" and "Follow in the browser" (per shared
  browser) in the session menu.

### Changed

* The live view never uses the browser's alert/confirm/prompt: its own dialogs,
  also for the page's dialogs ("Leave this page?").
* Dashboard: node, browser and engine cards are laid out for phones; their
  settings (default proxy, removing a peer, disconnecting a browser, engine
  defaults) moved behind a gear; "Show only" is "Filter"; "Add a node" is a
  sheet behind **Add node**.
* CI is split into `build`, `test` and `release` workflows (as in rbw): Rust
  jobs use rust-cache, Nix jobs keep their store between runs.
* The Nix package builds with crane: the dependencies are their own
  derivation, which neither source changes nor version bumps rebuild.
* Releases: `just release-prepare X.Y.Z`, then `just release-tag`. A version
  tag publishes Linux binaries and the signed browser extension, with
  checksums and build attestations.

### Fixed

* The extension no longer disconnects on daemon messages over 256 KB.

## [0.3.8] - 2026-10-20

### Added

* Shared browsers' live views: the vault button fills logins into a tab
  shared with control, only in its frames on the entry's sites.
* Passkeys in shared Chromium tabs with control: while a controlling live view
  watches, the page's request goes to the view and the vault signs it for the
  tab's own site. Unwatched, the browser's own dialog opens as usual.
* Live view zoom: two fingers (or Ctrl+wheel) magnify the picture, with sharper
  frames for shared browsers, which can't be resized.

## [0.3.7] - 2026-10-19

### Added

* Extension: "Follow live view" (on by default): the tab a live view switches
  to comes to the front in the shared browser.
* New browser session: connected browsers are listed with the nodes; for one,
  the dialog opens a tab there. "Public link" creates the share at launch.

### Changed

* Dashboard: "Expires in Nd" for offline browsers; "Clean up" moved to the
  Recordings toolbar; the "Live view" menu entry is gone.

## [0.3.6] - 2026-10-19

### Fixed

* Shared browsers' live views stream a screencast instead of a picture a second.

### Added

* + in a shared browser's live view works as in a regular session.
* Session menu: picture quality slider, remembered per viewer.

## [0.3.5] - 2026-10-19

### Changed

* Faster shared-browser live views: TCP_NODELAY on the daemon's sockets, and
  the extension keeps up to four frames in flight to viewers.
* With no live shared tab, an address typed in the live view opens the
  browser's first tab.

## [0.3.4] - 2026-10-19

### Added

* Shared and unshared tabs reach live views in about 100 ms (long poll).

### Changed

* "Reconnects after restart" reads "Key expiry disabled".

## [0.3.3] - 2026-10-19

### Added

* "Share all tabs" (on by default); a connected browser is listed before
  anything is shared; controllers can open its first tab.

## [0.3.2] - 2026-10-19

### Changed

* The Firefox companion speaks WebDriver BiDi instead of Marionette.

## [0.3.1] - 2026-10-19

### Added

* Shared browsers record like sessions; controllers open tabs remotely; the
  extension updates itself and reports its version.
* Offline remembered browsers are forgotten after 24 hours by default
  (`--browser-forget-after-hours`).

## [0.3.0] - 2026-10-19

### Added

* Shared tabs are relayed over CDP for live views; control is kept across
  navigation; redesigned extension popup and pairing.

## [0.2.0] - 2026-10-16

### Added

* Command line, terminal UI and MCP improvements, profile archives and
  transfers, secret masking, and the code split into modules (no changelog
  was kept before 0.3.0; see the git history).

## [0.1.0] - 2026-10-10

### Added

* First release: managed Chromium and Firefox sessions with CDP multiplexing,
  virtual displays and the mobile live view (handoff).
